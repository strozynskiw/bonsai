//! `/init`, `/test` and the runtime of their actions.

use super::*;

#[tokio::test]
async fn init_handoff_starts_coding_agent_with_project_aware_workflow_prompt() {
    let (runtime_tx, _runtime_rx) = mpsc::unbounded_channel();
    let mut tasks = TaskController::new(runtime_tx);
    let (provider, requests) = CapturingProvider::new();
    let agent = test_agent(Box::new(provider));
    let mut app = app();

    let started = initialize_agents_md(&mut app, &mut tasks, agent, Arc::new(NullSink)).await;

    assert!(started, "init command should start a focused agent run");
    assert_eq!(app.view, View::Agent);
    assert_eq!(app.task_state, TaskState::Running);
    assert_eq!(app.active_mode(), AgentMode::Coding);
    assert!(tasks.is_busy());

    tokio::time::timeout(Duration::from_secs(1), async {
        while tasks.poll_finished().await.is_none() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("init workflow run should finish");

    let requests = requests.lock().await;
    assert_eq!(requests.len(), 1);
    assert!(
        requests[0]
            .iter()
            .any(|message| message.contains("project-aware root `AGENTS.md`")),
        "request messages: {:?}",
        requests[0]
    );
    assert!(
        requests[0]
            .iter()
            .any(|message| message.contains("exactly two choices")),
        "request messages: {:?}",
        requests[0]
    );
}

#[tokio::test]
async fn test_handoff_uses_detected_profile_and_bounded_workflow_prompt() {
    let root = tempfile::TempDir::new().unwrap();
    std::fs::write(
        root.path().join("Cargo.toml"),
        "[package]\nname='verify-me'\n",
    )
    .unwrap();
    std::fs::write(root.path().join("Cargo.lock"), "").unwrap();
    let (runtime_tx, _runtime_rx) = mpsc::unbounded_channel();
    let mut tasks = TaskController::new(runtime_tx);
    let (provider, requests) = CapturingProvider::new();
    let agent = test_agent(Box::new(provider));
    let mut app = app();

    let started =
        run_test_profile(&mut app, &mut tasks, agent, Arc::new(NullSink), root.path()).await;

    assert!(started);
    tokio::time::timeout(Duration::from_secs(1), async {
        loop {
            if tasks.poll_finished().await.is_some() {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("verification workflow should finish");
    let requests = requests.lock().await;
    assert_eq!(requests.len(), 1);
    let prompt = requests[0].join("\n");
    assert!(prompt.contains("cargo test --locked"));
    assert!(prompt.contains("Run each command once"));
    assert!(prompt.contains("Before a failure, do not edit files"));
    assert!(prompt.contains("typed recovery event"));
    assert!(prompt.contains("final git status"));
}

#[tokio::test]
async fn runtime_action_catalog_replacement_preserves_inflight_dependencies() {
    let temp_dir = tempfile::TempDir::new().unwrap();
    let storage = Storage::open_at(temp_dir.path().join("bonsai.db"))
        .await
        .unwrap();
    let (sender, _receiver) = mpsc::unbounded_channel();
    let mut current = runtime_action_deps(
        &storage,
        temp_dir.path(),
        SessionId::from_raw(1),
        Arc::new(Mutex::new(authorized_codex_store())),
        sender,
    );
    let in_flight = current.clone();
    let previous_registry = in_flight.registry.clone();
    let previous_catalog = in_flight.model_catalog.clone();
    let registry = Arc::new(ProviderRegistry::default_registry());
    let catalog = Arc::new(crate::model_catalog::ModelCatalog::load_builtin().unwrap());
    RuntimeActionDeps::replace_catalog(&mut current, registry.clone(), catalog.clone());
    assert!(!Arc::ptr_eq(&current, &in_flight));
    assert!(Arc::ptr_eq(&current.registry, &registry));
    assert!(Arc::ptr_eq(&current.model_catalog, &catalog));
    assert!(Arc::ptr_eq(&in_flight.registry, &previous_registry));
    assert!(Arc::ptr_eq(&in_flight.model_catalog, &previous_catalog));
    assert!(Arc::ptr_eq(&current.agent, &in_flight.agent));
    assert!(Arc::ptr_eq(
        &current.active_session_id,
        &in_flight.active_session_id
    ));
}
