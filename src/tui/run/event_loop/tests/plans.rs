//! Making, starting, advancing and discarding plans.

use super::*;

#[test]
fn safe_plan_start_confirmation_accepts_only_exact_scoped_words_once() {
    for input in ["go", "GO", " continue "] {
        let mut app = app();
        app.plan_run.pending_safe_plan_start_confirmation = true;
        assert!(take_safe_plan_start_confirmation(&mut app, input));
        assert!(!app.plan_run.pending_safe_plan_start_confirmation);
        assert!(
            !take_safe_plan_start_confirmation(&mut app, input),
            "confirmation authority must be one-shot"
        );
    }

    for input in [
        "yes",
        "go ahead and delete it",
        "continue with deployment",
        "allow",
        "approve",
    ] {
        let mut app = app();
        app.plan_run.pending_safe_plan_start_confirmation = true;
        assert!(!take_safe_plan_start_confirmation(&mut app, input));
        assert!(!app.plan_run.pending_safe_plan_start_confirmation);
    }
}

fn split_plan() -> crate::plan::PlanDoc {
    let task = |id: &str| crate::plan::PlanTask {
        id: Some(crate::plan::PlanTaskId::try_from(id.to_owned()).unwrap()),
        ..crate::plan::PlanTask::new(id)
    };
    crate::plan::PlanDoc {
        title: "Faster search".into(),
        tasks: vec![task("index"), task("query")],
        ..Default::default()
    }
}

#[tokio::test]
async fn batch_sends_the_goal_to_the_planner_and_starts_its_plan_in_parallel() {
    use crate::tui::event::{PickerModal, StartPlanMode};

    let folder = tempfile::TempDir::new().unwrap();
    let (storage, session_id) = storage_with_active_session(folder.path()).await;
    let session_store = Arc::new(Mutex::new(SessionStore::default()));
    let (sender, _receiver) = mpsc::unbounded_channel();
    let deps = runtime_action_deps(
        &storage,
        folder.path(),
        session_id,
        session_store,
        sender.clone(),
    );
    let mut app = app();
    let mut tasks = TaskController::new(sender);
    let mut repo_map = empty_repo_map_injector();

    app.composer.set_text("/batch make search faster".into());
    let resolved = resolve_composer_submit(&mut app).unwrap();
    assert_eq!(resolved.route, SubmissionRoute::SplitGoal);
    assert_eq!(
        resolved.content.input.discovery,
        crate::tool::discovery::DiscoveryMode::BatchDraft
    );
    assert_eq!(
        resolved.content.transcript_text,
        "/batch make search faster"
    );
    assert!(resolved.content.input.text.contains("make search faster"));
    submit_and_start_run(resolved, &mut app, &mut tasks, deps.clone(), &mut repo_map).await;
    assert_eq!(app.active_mode(), AgentMode::Planning);
    assert_eq!(
        app.activity.pending_title.as_deref(),
        Some("make search faster")
    );
    tasks.abort();
    app.reduce(AppAction::Core(CoreAction::SetTaskState(TaskState::Idle)));

    // The split is what `/start` offers first, as long as the plan allows it.
    let offered = |app: &AppState| match &app.modal {
        Some(ModalKind::Picker(PickerModal::StartPlanChoice { modes, cursor })) => {
            (*modes, *cursor)
        }
        other => panic!("{other:?}"),
    };
    *deps.plan_store.lock().await = split_plan();
    open_start_plan_choice(&mut app, &deps.plan_store).await;
    assert_eq!(offered(&app), (StartPlanMode::ALL, 2));
    deps.plan_store.lock().await.tasks[0].id = None;
    open_start_plan_choice(&mut app, &deps.plan_store).await;
    assert_eq!(offered(&app), (StartPlanMode::ONE_AGENT, 0));
    app.modal = None;

    // `/batch` alone says why this plan cannot run in parallel.
    let run = async |app: &mut AppState, tasks: &mut TaskController| {
        let (agent, sink) = (deps.agent.clone(), deps.sink.clone());
        run_plan_in_parallel(app, tasks, agent, sink, deps.plan_store.clone()).await
    };
    assert!(!run(&mut app, &mut tasks).await);
    assert_eq!(app.task_state, TaskState::Idle);
    let told = format!("{:?}", app.transcript.iter().last());
    assert!(told.contains("has no ID"), "{told}");

    *deps.plan_store.lock().await = split_plan();
    assert!(run(&mut app, &mut tasks).await);
    assert_eq!(app.task_state, TaskState::Running);
    assert_eq!(app.active_mode(), AgentMode::Coding);
    assert!(!app.plan_run.split_goal);
    tasks.abort();
    app.reduce(AppAction::Core(CoreAction::SetTaskState(TaskState::Idle)));

    // So does a plain go after the planner is done.
    app.plan_run.split_goal = true;
    app.plan_run.pending_safe_plan_start_confirmation = true;
    app.composer.set_text("go".into());
    let resolved = resolve_composer_submit(&mut app).unwrap();
    submit_and_start_run(resolved, &mut app, &mut tasks, deps.clone(), &mut repo_map).await;
    assert_eq!(app.task_state, TaskState::Running);
    assert!(!app.plan_run.split_goal);
    assert!(app.composer.content().text.is_empty());
    tasks.abort();
}

#[test]
fn safe_plan_start_confirmation_requires_prior_planning_completion() {
    let mut app = app();
    assert!(!take_safe_plan_start_confirmation(&mut app, "go"));
}

#[tokio::test]
async fn fresh_plan_protection_clears_an_empty_canvas_without_saving() {
    let temp_dir = tempfile::TempDir::new().unwrap();
    let (storage, session_id) = storage_with_active_session(temp_dir.path()).await;
    let plan_store: SharedPlanStore = Arc::new(Mutex::new(crate::plan::PlanDoc::default()));
    let mut app = app();

    protect_canvas_before_new_plan(&mut app, &storage, session_id, &plan_store)
        .await
        .unwrap();

    assert!(app.plan.is_empty());
    assert!(plan_store.lock().await.is_empty());
    assert!(app.session.saved_plan_id.is_none());
    assert!(
        storage
            .saved_plans_for_project(temp_dir.path(), 10)
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn fresh_plan_protection_saves_then_clears_an_unsaved_canvas() {
    let temp_dir = tempfile::TempDir::new().unwrap();
    let (storage, session_id) = storage_with_active_session(temp_dir.path()).await;
    let plan_store: SharedPlanStore = Arc::new(Mutex::new(sample_plan("Protect me")));
    let mut app = app();

    protect_canvas_before_new_plan(&mut app, &storage, session_id, &plan_store)
        .await
        .unwrap();

    assert!(app.plan.is_empty());
    assert!(plan_store.lock().await.is_empty());
    assert!(app.session.saved_plan_id.is_none());
    let saved = storage
        .saved_plans_for_project(temp_dir.path(), 10)
        .await
        .unwrap();
    assert_eq!(saved.len(), 1);
    assert_eq!(saved[0].title, "Protect me");
}

#[tokio::test]
async fn fresh_plan_protection_saves_then_clears_untitled_review_findings() {
    let temp_dir = tempfile::TempDir::new().unwrap();
    let (storage, session_id) = storage_with_active_session(temp_dir.path()).await;
    let mut review = crate::plan::PlanDoc::default();
    review.edit().add_finding(review_finding(
        "The payment transition contract drops duplicate callbacks",
    ));
    let plan_store: SharedPlanStore = Arc::new(Mutex::new(review));
    let mut app = app();

    protect_canvas_before_new_plan(&mut app, &storage, session_id, &plan_store)
        .await
        .unwrap();

    assert!(app.plan.is_empty());
    assert!(plan_store.lock().await.is_empty());
    let saved = storage
        .saved_plans_for_project(temp_dir.path(), 10)
        .await
        .unwrap();
    assert_eq!(saved.len(), 1);
    assert_eq!(
        saved[0].title,
        "The payment transition contract drops duplicate callbacks"
    );
    let snapshot = storage.load_saved_plan(saved[0].id).await.unwrap().unwrap();
    assert_eq!(snapshot.plan.findings.len(), 1);
}

#[tokio::test]
async fn fresh_plan_protection_refreshes_linked_plan_in_place() {
    let temp_dir = tempfile::TempDir::new().unwrap();
    let (storage, session_id) = storage_with_active_session(temp_dir.path()).await;
    let plan_store: SharedPlanStore = Arc::new(Mutex::new(sample_plan("First title")));
    let mut app = app();
    app.plan = plan_store.lock().await.clone();
    let saved = storage
        .save_plan_to_library(session_id, None, &app.plan, None)
        .await
        .unwrap();
    app.session.saved_plan_id = Some(saved.id);
    let saved_id = saved.id;
    plan_store.lock().await.edit().set_title("Refreshed title");

    protect_canvas_before_new_plan(&mut app, &storage, session_id, &plan_store)
        .await
        .unwrap();

    assert!(app.plan.is_empty());
    assert!(app.session.saved_plan_id.is_none());
    let saved = storage.load_saved_plan(saved_id).await.unwrap().unwrap();
    assert_eq!(saved.plan.title, "Refreshed title");
    assert_eq!(
        storage
            .saved_plans_for_project(temp_dir.path(), 10)
            .await
            .unwrap()
            .len(),
        1
    );
}

#[tokio::test]
async fn fresh_plan_protection_saves_then_clears_an_untitled_task_canvas() {
    let temp_dir = tempfile::TempDir::new().unwrap();
    let (storage, session_id) = storage_with_active_session(temp_dir.path()).await;
    let mut plan = crate::plan::PlanDoc::default();
    plan.edit().add_task("Untitled task");
    let plan_store: SharedPlanStore = Arc::new(Mutex::new(plan));
    let mut app = app();

    protect_canvas_before_new_plan(&mut app, &storage, session_id, &plan_store)
        .await
        .unwrap();

    assert!(app.plan.is_empty());
    assert!(plan_store.lock().await.is_empty());
    let saved = storage
        .saved_plans_for_project(temp_dir.path(), 10)
        .await
        .unwrap();
    assert_eq!(saved.len(), 1);
    assert_eq!(saved[0].title, "Untitled task");
    let snapshot = storage.load_saved_plan(saved[0].id).await.unwrap().unwrap();
    assert_eq!(snapshot.plan.tasks.len(), 1);
    assert_eq!(snapshot.plan.tasks[0].text, "Untitled task");
}

#[tokio::test]
async fn plan_save_sql_failure_keeps_private_diagnostics_off_the_canvas() {
    let dir = tempfile::TempDir::new().unwrap();
    let (storage, session) = storage_with_active_session(dir.path()).await;
    let saved = storage
        .save_plan_to_library(session, None, &sample_plan("Earlier plan"), None)
        .await
        .unwrap();
    let mut tx = storage.begin_write().await.unwrap();
    for trigger in [
        "CREATE TRIGGER reject_insert BEFORE INSERT ON saved_plans
         BEGIN SELECT RAISE(ABORT, 'private plan marker'); END",
        "CREATE TRIGGER reject_update BEFORE UPDATE ON saved_plans
         BEGIN SELECT RAISE(ABORT, 'private plan marker'); END",
    ] {
        sqlx::query(trigger).execute(&mut *tx).await.unwrap();
    }
    tx.commit().await.unwrap();

    let plan = sample_plan("Keep pending edits");
    let store: SharedPlanStore = Arc::new(Mutex::new(plan.clone()));
    for id in [None, Some(saved.id)] {
        let mut app = app();
        app.session.saved_plan_id = id;
        let error = protect_canvas_before_new_plan(&mut app, &storage, session, &store)
            .await
            .unwrap_err();
        // Command output and review setup render the entire error chain.
        let message = format!("{error:#}");
        assert!(!message.contains("private plan marker"));
        assert!(message.contains("/doctor") && message.contains("/plans"));
        assert_eq!(app.session.saved_plan_id, id);
        assert_eq!(app.plan, plan);
        assert_eq!(*store.lock().await, plan);
    }
}

#[tokio::test]
async fn start_new_plan_save_failure_keeps_coding_and_skips_continuation() {
    let temp_dir = tempfile::TempDir::new().unwrap();
    let (storage, session_id) = storage_with_active_session(temp_dir.path()).await;
    let missing_saved_plan_id = crate::storage::SavedPlanId::from_raw(i64::MAX);
    let plan = sample_plan("Keep after save failure");
    let plan_store: SharedPlanStore = Arc::new(Mutex::new(plan.clone()));
    let (runtime_tx, _runtime_rx) = mpsc::unbounded_channel();
    let mut tasks = TaskController::new(runtime_tx);
    let agent = test_agent(Box::new(CompleteProvider));
    let mut app = app();
    app.session.saved_plan_id = Some(missing_saved_plan_id);
    app.plan_run.pending_start_new_plan = true;
    let mut repo_map = empty_repo_map_injector();

    let started = maybe_start_new_plan(
        &mut app,
        &mut tasks,
        NewPlanContext {
            agent,
            sink: Arc::new(NullSink),
            repo_map: &mut repo_map,
            storage: &storage,
            current_session_id: session_id,
            plan_store: plan_store.clone(),
        },
    )
    .await;

    assert!(!started);
    assert_eq!(app.view, View::Agent);
    assert_eq!(app.active_mode(), AgentMode::Coding);
    assert_eq!(app.task_state, TaskState::Idle);
    assert!(!tasks.is_busy());
    assert!(!app.plan_run.pending_start_new_plan);
    assert_eq!(app.plan, plan);
    assert_eq!(*plan_store.lock().await, plan);
    assert_eq!(app.session.saved_plan_id, Some(missing_saved_plan_id));
}

#[tokio::test]
async fn implement_plan_task_runs_section_only_plan() {
    let (runtime_tx, _runtime_rx) = mpsc::unbounded_channel();
    let mut tasks = TaskController::new(runtime_tx);
    let (provider, requests) = CapturingProvider::new();

    tasks
        .start_implement_plan(
            test_agent(Box::new(provider)),
            section_only_plan("Saved section-only plan"),
            Arc::new(NullSink),
            None,
        )
        .expect("section-only plan should start implementation");

    tokio::time::timeout(Duration::from_secs(1), async {
        loop {
            if tasks.poll_finished().await.is_some() {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("implement plan run should finish");

    let requests = requests.lock().await;
    assert_eq!(requests.len(), 1);
    assert!(
        requests[0]
            .iter()
            .any(|message| message.contains("The plan on the canvas is ready")),
        "request messages: {:?}",
        requests[0]
    );
    assert!(
        requests[0]
            .iter()
            .any(|message| message.contains("Saved section-only plan")),
        "request messages: {:?}",
        requests[0]
    );
    assert!(
        requests[0]
            .iter()
            .any(|message| message.contains("Do the work without checklist tasks.")),
        "request messages: {:?}",
        requests[0]
    );
}

#[tokio::test]
async fn start_handoff_seeds_visible_todos_and_sends_plan_context() {
    let (runtime_tx, _runtime_rx) = mpsc::unbounded_channel();
    let mut tasks = TaskController::new(runtime_tx);
    let (provider, requests) = CapturingProvider::new();
    let agent = test_agent(Box::new(provider));
    let todo_store = Arc::new(Mutex::new(crate::todo::TodoStore::new()));
    let plan_store = Arc::new(Mutex::new(sample_plan("Start handoff plan")));
    let mut app = app();

    let started = implement_plan(
        &mut app,
        &mut tasks,
        agent.clone(),
        Arc::new(NullSink),
        todo_store.clone(),
        plan_store,
    )
    .await;

    assert!(started, "non-empty plan should start implementation");
    assert_eq!(app.view, View::Agent);
    assert_eq!(
        app.session.summary, "Start handoff plan",
        "/start should move the plan title to the session title"
    );
    assert_eq!(app.todo.len(), 1);
    assert_eq!(app.todo[0].content, "Ship it");
    assert_eq!(app.todo[0].status, crate::todo::TodoStatus::InProgress);
    let stored_todos = todo_store.lock().await.todos().to_vec();
    assert_eq!(stored_todos, app.todo);

    tokio::time::timeout(Duration::from_secs(1), async {
        loop {
            if tasks.poll_finished().await.is_some() {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("implement plan run should finish");

    let requests = requests.lock().await;
    assert_eq!(requests.len(), 1);
    assert!(
        requests[0]
            .iter()
            .any(|message| message.contains("Start handoff plan")),
        "request messages: {:?}",
        requests[0]
    );
    assert!(
        requests[0]
            .iter()
            .any(|message| message.contains("Ship it")),
        "request messages: {:?}",
        requests[0]
    );
    assert!(
        requests[0]
            .iter()
            .any(|message| message.contains("Use todowrite explicitly")),
        "request messages: {:?}",
        requests[0]
    );
    assert!(
        requests[0]
            .iter()
            .any(|message| message.contains("[in_progress] Ship it")),
        "request messages: {:?}",
        requests[0]
    );
}

#[tokio::test]
async fn start_handoff_uses_markdown_checklist_fallback_as_todos() {
    let (runtime_tx, _runtime_rx) = mpsc::unbounded_channel();
    let mut tasks = TaskController::new(runtime_tx);
    let (provider, requests) = CapturingProvider::new();
    let agent = test_agent(Box::new(provider));
    let todo_store = Arc::new(Mutex::new(crate::todo::TodoStore::new()));
    let mut plan = crate::plan::PlanDoc::default();
    plan.edit().set_title("Markdown checklist plan");
    plan.edit().set_section(
        "Implementation",
        "- [ ] Extract todos from markdown\n- [ ] Send prompt context",
    );
    let plan_store = Arc::new(Mutex::new(plan));
    let mut app = app();

    let started = implement_plan(
        &mut app,
        &mut tasks,
        agent.clone(),
        Arc::new(NullSink),
        todo_store.clone(),
        plan_store,
    )
    .await;

    assert!(
        started,
        "markdown-checklist plan should start implementation"
    );
    assert_eq!(app.todo.len(), 2);
    assert_eq!(app.todo[0].content, "Extract todos from markdown");
    assert_eq!(app.todo[0].status, crate::todo::TodoStatus::InProgress);
    assert_eq!(app.todo[1].content, "Send prompt context");
    assert_eq!(app.todo[1].status, crate::todo::TodoStatus::Pending);

    tokio::time::timeout(Duration::from_secs(1), async {
        loop {
            if tasks.poll_finished().await.is_some() {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("implement plan run should finish");

    let requests = requests.lock().await;
    assert_eq!(requests.len(), 1);
    assert!(
        requests[0]
            .iter()
            .any(|message| message.contains("[in_progress] Extract todos from markdown")),
        "request messages: {:?}",
        requests[0]
    );
}

#[tokio::test]
async fn deferred_command_waits_for_fresh_plan_transition() {
    let temp_dir = tempfile::TempDir::new().unwrap();
    let (storage, session_id) = storage_with_active_session(temp_dir.path()).await;
    let plan_store: SharedPlanStore = Arc::new(Mutex::new(sample_plan("Protect this plan")));
    let (runtime_tx, _runtime_rx) = mpsc::unbounded_channel();
    let mut tasks = TaskController::new(runtime_tx);
    let agent = test_agent(Box::new(CompleteProvider));
    let mut app = app();
    app.plan_run.pending_start_new_plan = true;
    app.reduce(AppAction::Input(InputAction::Queue(
        crate::tui::event::QueueAction::QueueDeferredCommand {
            input: "/new-plan".to_string(),
            label: "/new-plan".to_string(),
        },
    )));

    let started_deferred = start_next_deferred_command_if_idle(
        &mut app,
        &mut tasks,
        agent.clone(),
        Arc::new(Mutex::new(SessionStore::default())),
        temp_dir.path(),
        DeferredCommandDeps {
            registry: Arc::new(ProviderRegistry::default_registry()),
            model_catalog: test_model_catalog(),
            storage: Some(&storage),
        },
    )
    .await;

    assert!(!started_deferred);
    assert_eq!(app.task_state, TaskState::Idle);
    assert!(!tasks.is_busy());
    assert_eq!(app.queue.deferred_commands.len(), 1);

    let mut repo_map = empty_repo_map_injector();
    let started_new_plan = maybe_start_new_plan(
        &mut app,
        &mut tasks,
        NewPlanContext {
            agent,
            sink: Arc::new(NullSink),
            repo_map: &mut repo_map,
            storage: &storage,
            current_session_id: session_id,
            plan_store,
        },
    )
    .await;

    assert!(started_new_plan);
    assert_eq!(
        storage
            .saved_plans_for_project(temp_dir.path(), 10)
            .await
            .unwrap()[0]
            .title,
        "Protect this plan"
    );
}

#[tokio::test]
async fn a_fresh_plan_that_produces_no_draft_is_reported_once() {
    let (runtime_tx, _runtime_rx) = mpsc::unbounded_channel();
    let mut tasks = TaskController::new(runtime_tx);
    let mut app = app();
    let plan_store: SharedPlanStore = Arc::new(Mutex::new(crate::plan::PlanDoc::default()));
    app.plan_run.fresh_plan_awaiting_draft = true;

    // The planning run is still going: the verdict has to wait for it.
    app.task_state = TaskState::Running;
    assert!(!maybe_report_empty_fresh_plan(&mut app, &mut tasks, &plan_store).await);
    assert!(app.plan_run.fresh_plan_awaiting_draft);

    // Idle with an empty canvas: say so, exactly once.
    app.task_state = TaskState::Idle;
    assert!(maybe_report_empty_fresh_plan(&mut app, &mut tasks, &plan_store).await);
    assert!(!app.plan_run.fresh_plan_awaiting_draft);
    assert!(!maybe_report_empty_fresh_plan(&mut app, &mut tasks, &plan_store).await);
}

#[tokio::test]
async fn a_fresh_plan_parked_on_background_work_waits_for_the_draft() {
    let (runtime_tx, _runtime_rx) = mpsc::unbounded_channel();
    let mut tasks = TaskController::new(runtime_tx);
    let mut app = app();
    let plan_store: SharedPlanStore = Arc::new(Mutex::new(crate::plan::PlanDoc::default()));
    app.plan_run.fresh_plan_awaiting_draft = true;
    // A run that parks on background work reports `Idle` while the parked work
    // can still write the draft, so the verdict has to wait for it.
    app.task_state = TaskState::Idle;
    app.queue.waiting_for_background_work = Some(crate::background_wake::BackgroundWorkWait {
        subscription_id: 1,
        requester_generation: 1,
        target_kind: crate::storage::BackgroundWakeTargetKind::BackgroundTask,
        target_id: "task-1".to_string(),
        target_incarnation: "inc-1".to_string(),
        observed_version: 0,
    });

    assert!(!maybe_report_empty_fresh_plan(&mut app, &mut tasks, &plan_store).await);
    assert!(app.plan_run.fresh_plan_awaiting_draft);

    app.queue.waiting_for_background_work = None;
    assert!(maybe_report_empty_fresh_plan(&mut app, &mut tasks, &plan_store).await);
}

#[tokio::test]
async fn a_drafted_fresh_plan_clears_the_watch_without_a_warning() {
    let (runtime_tx, _runtime_rx) = mpsc::unbounded_channel();
    let mut tasks = TaskController::new(runtime_tx);
    let mut app = app();
    app.task_state = TaskState::Idle;
    app.plan_run.fresh_plan_awaiting_draft = true;
    // The planning turn writes through the shared store, not `app.plan`.
    let plan_store: SharedPlanStore = Arc::new(Mutex::new(sample_plan("Fresh canvas")));

    assert!(!maybe_report_empty_fresh_plan(&mut app, &mut tasks, &plan_store).await);
    assert!(!app.plan_run.fresh_plan_awaiting_draft);
}

#[test]
fn finished_planning_run_snaps_plan_canvas_to_top() {
    let mut app = app();
    app.reduce(AppAction::Core(CoreAction::SetView(View::Plan)));
    let mut edited = false;

    // The planner's edits auto-follow to the bottom while the run is live.
    let mut plan = app.plan.clone();
    plan.edit()
        .set_section("Summary", "Ship the summary at the top.");
    sync_plan_store_snapshot(&mut app, &plan, Some(AgentMode::Planning), &mut edited);
    assert!(edited, "a planning edit arms the plan-ready snap");
    assert_eq!(app.scroll.plan_scroll, u16::MAX);

    assert!(
        !show_plan_top_when_ready(&mut app, Some(AgentMode::Planning), true, &mut edited),
        "a live run keeps auto-following the newest edit"
    );
    assert_eq!(app.scroll.plan_scroll, u16::MAX);

    // The run ends: the ready plan opens on its summary, once.
    assert!(show_plan_top_when_ready(&mut app, None, false, &mut edited));
    assert_eq!(app.scroll.plan_scroll, 0);
    assert!(!edited, "the arm is consumed");

    // Later idle frames must not fight a manual scroll.
    app.reduce(AppAction::Scroll(ScrollAction::SetPlanScroll(12)));
    assert!(!show_plan_top_when_ready(
        &mut app,
        None,
        false,
        &mut edited
    ));
    assert_eq!(app.scroll.plan_scroll, 12);
}

// The snap is keyed on the run, not the visible pane: switching to the chat
// view while the planner works must not lose the reset.
#[test]
fn finished_planning_run_snaps_top_from_the_agent_view() {
    let mut app = app();
    app.reduce(AppAction::Core(CoreAction::SetView(View::Agent)));
    let mut edited = false;

    let mut plan = app.plan.clone();
    plan.edit().set_section("Summary", "Summary first.");
    sync_plan_store_snapshot(&mut app, &plan, Some(AgentMode::Planning), &mut edited);
    assert_eq!(app.scroll.plan_scroll, u16::MAX);

    assert!(show_plan_top_when_ready(&mut app, None, false, &mut edited));
    assert_eq!(app.scroll.plan_scroll, 0);
}

#[test]
fn finished_non_planning_run_keeps_plan_scroll() {
    let mut app = app();
    app.reduce(AppAction::Core(CoreAction::SetView(View::Agent)));
    app.plan = sample_plan("Implementation plan");
    app.scroll.plan_scroll = 9;

    let mut edited = false;
    assert!(!show_plan_top_when_ready(
        &mut app,
        Some(AgentMode::Coding),
        true,
        &mut edited
    ));
    assert!(
        !show_plan_top_when_ready(&mut app, None, false, &mut edited),
        "only a finished planning run repositions the canvas"
    );
    assert_eq!(app.scroll.plan_scroll, 9);
}

#[test]
// A planning turn that never touched the canvas must not move a plan the user
// parked by hand.
fn planning_run_without_plan_edits_keeps_plan_scroll() {
    let mut app = app();
    app.reduce(AppAction::Core(CoreAction::SetView(View::Plan)));
    app.plan = sample_plan("Parked plan");
    app.scroll.plan_scroll = 7;

    let mut edited = false;
    assert!(!show_plan_top_when_ready(
        &mut app,
        Some(AgentMode::Planning),
        true,
        &mut edited
    ));
    assert!(!show_plan_top_when_ready(
        &mut app,
        None,
        false,
        &mut edited
    ));
    assert_eq!(app.scroll.plan_scroll, 7);
}

// A follow-on coding run (plan implementation, goal continuation) owns the
// canvas after the planner stops, so its edits auto-follow: the armed snap must
// be dropped instead of firing when that run ends.
#[test]
fn follow_on_coding_run_drops_a_stale_plan_ready_arm() {
    let mut app = app();
    app.reduce(AppAction::Core(CoreAction::SetView(View::Plan)));
    let mut edited = false;

    let mut plan = app.plan.clone();
    plan.edit().set_title("Ready plan");
    sync_plan_store_snapshot(&mut app, &plan, Some(AgentMode::Planning), &mut edited);
    assert!(edited);

    assert!(!show_plan_top_when_ready(
        &mut app,
        Some(AgentMode::Coding),
        true,
        &mut edited
    ));
    assert!(!edited, "the coding run supersedes the planning run");
    assert!(!show_plan_top_when_ready(
        &mut app,
        None,
        false,
        &mut edited
    ));
    assert_eq!(app.scroll.plan_scroll, u16::MAX);
}

// Nothing to show the top of: an empty canvas consumes the arm without moving.
#[test]
fn finished_planning_run_with_empty_plan_keeps_scroll() {
    let mut app = app();
    app.scroll.plan_scroll = 3;
    let mut edited = true;

    assert!(!show_plan_top_when_ready(
        &mut app,
        None,
        false,
        &mut edited
    ));
    assert_eq!(app.scroll.plan_scroll, 3);
    assert!(!edited, "the arm is consumed even with nothing to show");
}

#[test]
fn persistence_command_parses_discard() {
    assert_eq!(
        persistence_command("/discard"),
        Some(PersistenceCommand::DiscardPlan)
    );
}

#[test]
fn persistence_command_parses_new_plan() {
    assert_eq!(
        persistence_command("/new-plan"),
        Some(PersistenceCommand::NewPlan)
    );
}

#[tokio::test]
async fn new_plan_clears_canvas_but_keeps_transcript() {
    let temp_dir = tempfile::TempDir::new().unwrap();
    let (storage, session_id) = storage_with_active_session(temp_dir.path()).await;
    let mut current = session_id;
    let mut signatures = zero_signatures();
    let mut state = PersistenceCommandState {
        current_session_id: &mut current,
        signatures: &mut signatures,
    };
    let mut app = app();
    app.plan = sample_plan("Reset me");
    app.transcript.push(TranscriptItem::UserMessage {
        text: "keep this chat".to_string(),
    });

    apply_persistence_command(
        PersistenceCommand::NewPlan,
        &mut app,
        persistence_deps(&storage, temp_dir.path(), session_id),
        &mut state,
    )
    .await
    .unwrap();

    assert!(app.plan.is_empty(), "the canvas should clear");
    assert!(
        app.session.saved_plan_id.is_none(),
        "the saved-plan binding should drop"
    );
    assert!(
        !app.transcript.is_empty(),
        "the transcript must survive /new-plan"
    );
    assert!(app.modal.is_none(), "/new-plan never opens a modal");
}

#[tokio::test]
async fn new_plan_unbinds_saved_plan_without_deleting_record() {
    let temp_dir = tempfile::TempDir::new().unwrap();
    let (storage, session_id) = storage_with_active_session(temp_dir.path()).await;
    let mut current = session_id;
    let mut signatures = zero_signatures();
    let mut state = PersistenceCommandState {
        current_session_id: &mut current,
        signatures: &mut signatures,
    };
    let mut app = app();
    app.plan = sample_plan("Saved one");

    // Save → links the canvas to a library record.
    apply_persistence_command(
        PersistenceCommand::SavePlan,
        &mut app,
        persistence_deps(&storage, temp_dir.path(), session_id),
        &mut state,
    )
    .await
    .unwrap();
    let saved_id = app.session.saved_plan_id.expect("plan should be saved");

    // /new-plan resets the canvas but leaves the saved record intact.
    apply_persistence_command(
        PersistenceCommand::NewPlan,
        &mut app,
        persistence_deps(&storage, temp_dir.path(), session_id),
        &mut state,
    )
    .await
    .unwrap();

    assert!(app.plan.is_empty(), "the canvas should clear");
    assert!(
        app.session.saved_plan_id.is_none(),
        "the saved-plan binding should drop without a confirm modal"
    );
    assert!(app.modal.is_none(), "/new-plan never opens a confirm modal");
    assert!(
        storage.load_saved_plan(saved_id).await.unwrap().is_some(),
        "the saved record must survive /new-plan"
    );
}

#[tokio::test]
async fn new_plan_is_noop_when_busy() {
    let temp_dir = tempfile::TempDir::new().unwrap();
    let (storage, session_id) = storage_with_active_session(temp_dir.path()).await;
    let mut current = session_id;
    let mut signatures = zero_signatures();
    let mut state = PersistenceCommandState {
        current_session_id: &mut current,
        signatures: &mut signatures,
    };
    let mut app = app();
    app.plan = sample_plan("Busy");
    app.task_state = TaskState::Running;

    apply_persistence_command(
        PersistenceCommand::NewPlan,
        &mut app,
        persistence_deps(&storage, temp_dir.path(), session_id),
        &mut state,
    )
    .await
    .unwrap();

    assert!(
        !app.plan.is_empty(),
        "a busy /new-plan must not clear the canvas"
    );
    assert!(app.modal.is_none());
}

#[tokio::test]
async fn discard_unsaved_plan_clears_canvas_without_prompt() {
    let temp_dir = tempfile::TempDir::new().unwrap();
    let (storage, session_id) = storage_with_active_session(temp_dir.path()).await;
    let mut current = session_id;
    let mut signatures = zero_signatures();
    let mut state = PersistenceCommandState {
        current_session_id: &mut current,
        signatures: &mut signatures,
    };
    let mut app = app();
    app.plan = sample_plan("Throwaway");
    assert!(app.session.saved_plan_id.is_none());

    apply_persistence_command(
        PersistenceCommand::DiscardPlan,
        &mut app,
        persistence_deps(&storage, temp_dir.path(), session_id),
        &mut state,
    )
    .await
    .unwrap();

    assert!(app.plan.is_empty(), "an unsaved canvas should clear");
    assert!(app.modal.is_none(), "an unsaved discard should not prompt");
    assert!(app.session.saved_plan_id.is_none());
}

#[tokio::test]
async fn discard_saved_plan_opens_confirm_without_deleting() {
    let temp_dir = tempfile::TempDir::new().unwrap();
    let (storage, session_id) = storage_with_active_session(temp_dir.path()).await;
    let mut current = session_id;
    let mut signatures = zero_signatures();
    let mut state = PersistenceCommandState {
        current_session_id: &mut current,
        signatures: &mut signatures,
    };
    let mut app = app();
    app.plan = sample_plan("Saved one");

    apply_persistence_command(
        PersistenceCommand::SavePlan,
        &mut app,
        persistence_deps(&storage, temp_dir.path(), session_id),
        &mut state,
    )
    .await
    .unwrap();
    let saved_id = app.session.saved_plan_id.expect("plan should be saved");

    apply_persistence_command(
        PersistenceCommand::DiscardPlan,
        &mut app,
        persistence_deps(&storage, temp_dir.path(), session_id),
        &mut state,
    )
    .await
    .unwrap();

    assert!(
        matches!(
            app.modal,
            Some(ModalKind::Confirm(crate::tui::event::ConfirmModal::PlanDiscard { saved_plan_id, .. })) if saved_plan_id == saved_id
        ),
        "discarding a saved plan should open the confirm modal"
    );
    assert!(!app.plan.is_empty(), "nothing should clear before confirm");
    assert!(
        storage.load_saved_plan(saved_id).await.unwrap().is_some(),
        "the saved record must survive until confirm"
    );
}

#[tokio::test]
async fn discard_is_noop_when_empty_or_busy() {
    let temp_dir = tempfile::TempDir::new().unwrap();
    let (storage, session_id) = storage_with_active_session(temp_dir.path()).await;
    let mut current = session_id;
    let mut signatures = zero_signatures();
    let mut state = PersistenceCommandState {
        current_session_id: &mut current,
        signatures: &mut signatures,
    };

    // Empty canvas → nothing to discard.
    let mut empty_app = app();
    apply_persistence_command(
        PersistenceCommand::DiscardPlan,
        &mut empty_app,
        persistence_deps(&storage, temp_dir.path(), session_id),
        &mut state,
    )
    .await
    .unwrap();
    assert!(empty_app.modal.is_none());

    // Busy → refused even with a plan on the canvas.
    let mut busy_app = app();
    busy_app.plan = sample_plan("Busy");
    busy_app.task_state = TaskState::Running;
    apply_persistence_command(
        PersistenceCommand::DiscardPlan,
        &mut busy_app,
        persistence_deps(&storage, temp_dir.path(), session_id),
        &mut state,
    )
    .await
    .unwrap();
    assert!(
        !busy_app.plan.is_empty(),
        "a busy discard must not clear the plan"
    );
    assert!(busy_app.modal.is_none());
}

#[tokio::test]
async fn discard_confirm_deletes_saved_record_and_clears_canvas() {
    let temp_dir = tempfile::TempDir::new().unwrap();
    let (storage, session_id) = storage_with_active_session(temp_dir.path()).await;
    let (runtime_tx, _runtime_rx) = mpsc::unbounded_channel();
    let mut tasks = TaskController::new(runtime_tx.clone());
    let mut current = session_id;
    let mut signatures = zero_signatures();
    let mut state = PersistenceCommandState {
        current_session_id: &mut current,
        signatures: &mut signatures,
    };
    let mut app = app();
    app.plan = sample_plan("To delete");

    apply_persistence_command(
        PersistenceCommand::SavePlan,
        &mut app,
        persistence_deps(&storage, temp_dir.path(), session_id),
        &mut state,
    )
    .await
    .unwrap();
    let saved_id = app.session.saved_plan_id.expect("plan should be saved");
    app.modal = Some(ModalKind::Confirm(
        crate::tui::event::ConfirmModal::PlanDiscard {
            saved_plan_id: saved_id,
            title: app.plan.title.clone(),
        },
    ));

    let (interaction, _interaction_rx) = InteractionService::new();
    let result = handle_runtime_action(
        AppAction::Effect(EffectAction::PlanDiscardConfirmSubmit),
        &mut app,
        &mut tasks,
        Arc::new(RuntimeActionDeps {
            interaction: Arc::new(interaction),
            runtime_sender: runtime_tx,
            agent: test_agent(Box::new(CompleteProvider)),
            memory: None,
            yolo_mode: crate::yolo::YoloMode::new(),
            session_store: Arc::new(Mutex::new(SessionStore::default())),
            permissions: crate::permissions::PermissionManager::memory_only(),
            domain_permissions: crate::permissions::PermissionManager::memory_only_domains(),
            registry: Arc::new(ProviderRegistry::default_registry()),
            model_catalog: test_model_catalog(),
            storage: (storage).clone(),
            project_root: (temp_dir.path()).to_path_buf(),
            session_project_root: (temp_dir.path()).to_path_buf(),
            active_session_id: Arc::new(Mutex::new(Some(session_id))),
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
    assert!(app.modal.is_none(), "the modal should close after confirm");
    assert!(app.plan.is_empty(), "the canvas should clear after confirm");
    assert!(app.session.saved_plan_id.is_none());
    assert!(
        storage.load_saved_plan(saved_id).await.unwrap().is_none(),
        "the saved record should be deleted"
    );
}

#[tokio::test]
async fn halt_folds_completed_todos_into_plan_so_continue_resumes_in_place() {
    use crate::todo::{TodoItem, TodoStatus};

    // Session 239 regression: a phased run halts after finishing its phase's
    // todos; the plan canvas must absorb those completions so the
    // first-pending-phase scan does not re-run finished work.
    let mut doc = crate::plan::PlanDoc::default();
    {
        let mut editor = doc.edit();
        editor.add_phase("One");
        editor.add_phase("Two");
        editor
            .add_task_to_phase("One", "Implement Vec3 module")
            .unwrap();
        editor
            .add_task_to_phase("One", "Implement renderer")
            .unwrap();
        editor.add_task_to_phase("Two", "Write docs").unwrap();
    }
    let plan_store: SharedPlanStore = Arc::new(tokio::sync::Mutex::new(doc));

    let mut todos = crate::todo::TodoStore::new();
    todos.set_todos(vec![
        TodoItem {
            content: "Implement Vec3 module".to_string(),
            status: TodoStatus::Completed,
        },
        TodoItem {
            content: "Implement renderer".to_string(),
            status: TodoStatus::InProgress,
        },
    ]);
    let todo_store: SharedTodoStore = Arc::new(tokio::sync::Mutex::new(todos));

    let plan = fold_completed_todos_into_plan(&todo_store, &plan_store)
        .await
        .expect("completed todos should update the plan");

    // Completed todo is now done on the canvas; unfinished work stays pending,
    // so the resume position is phase One's second task — not the phase start.
    let items = plan.phase_todo_items(0);
    assert_eq!(items[0].status, TodoStatus::Completed);
    assert_ne!(items[1].status, TodoStatus::Completed);
    assert_eq!(plan.next_phase_with_pending(None), Some(0));

    // With every todo of the phase completed, the phase no longer registers as
    // pending and /continue moves on to phase Two.
    {
        let mut todos = todo_store.lock().await;
        todos.set_todos(vec![TodoItem {
            content: "Implement renderer".to_string(),
            status: TodoStatus::Completed,
        }]);
    }
    let plan = fold_completed_todos_into_plan(&todo_store, &plan_store)
        .await
        .expect("second fold should update the plan");
    assert_eq!(plan.next_phase_with_pending(None), Some(1));
}
