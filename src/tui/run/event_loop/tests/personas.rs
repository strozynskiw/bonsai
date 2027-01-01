//! Switching between coding and planning.

use super::*;

fn tool_schema_entry(report: &crate::agent::ContextReport) -> Option<&crate::agent::ContextEntry> {
    report
        .entries
        .iter()
        .find(|entry| entry.role == crate::agent::ContextRole::ToolSchema)
}

#[test]
fn agent_mode_for_view_maps_correctly() {
    assert_eq!(agent_mode_for_view(View::Agent), AgentMode::Coding);
    assert_eq!(agent_mode_for_view(View::Plan), AgentMode::Planning);
}

#[test]
fn toggle_view_cycles_personas_and_syncs_view() {
    // The switcher cycles the cyclable personas; `view` follows (only planning uses the
    // canvas, so every other persona maps to the agent view).
    let mut app = app();
    assert_eq!(app.view, View::Agent);
    assert_eq!(app.active_mode(), AgentMode::Coding);

    app.reduce(AppAction::Core(CoreAction::ToggleView));
    assert_eq!(app.active_mode(), AgentMode::Planning);
    assert_eq!(app.view, View::Plan);

    app.reduce(AppAction::Core(CoreAction::ToggleView));
    assert_eq!(app.active_mode(), AgentMode::Coding);
    assert_eq!(app.view, View::Agent);
}

#[test]
fn set_view_syncs_active_mode() {
    let mut app = app();
    app.reduce(AppAction::Core(CoreAction::SetView(View::Plan)));
    assert_eq!(app.active_mode(), AgentMode::Planning);

    app.reduce(AppAction::Core(CoreAction::SetView(View::Agent)));
    assert_eq!(app.active_mode(), AgentMode::Coding);
}

#[tokio::test]
async fn sync_agent_mode_and_refresh_updates_latest_report() {
    let mut app = app();
    let agent = agent_with_distinct_registries();

    app.view = View::Agent;
    app.persona.active_persona = crate::agent::ActivePersona::Builtin(AgentMode::Coding);
    sync_agent_mode_and_refresh(&mut app, agent.clone()).await;
    let coding_report = app
        .latest_context_report
        .clone()
        .expect("coding report should be stored");
    let coding_entry =
        tool_schema_entry(&coding_report).expect("coding report has a tool-schema entry");
    assert!(
        coding_entry.text.contains("1 active tool definitions"),
        "coding entry text: {}",
        coding_entry.text
    );

    app.view = View::Plan;
    app.persona.active_persona = crate::agent::ActivePersona::Builtin(AgentMode::Planning);
    sync_agent_mode_and_refresh(&mut app, agent.clone()).await;
    let planning_report = app
        .latest_context_report
        .clone()
        .expect("planning report should be stored");
    let planning_entry =
        tool_schema_entry(&planning_report).expect("planning report has a tool-schema entry");
    assert!(
        planning_entry.text.contains("2 active tool definitions"),
        "planning entry text: {}",
        planning_entry.text
    );
    assert_ne!(
        coding_entry.text, planning_entry.text,
        "tool-schema count should change with the view"
    );
}

#[tokio::test]
async fn sync_agent_mode_and_refresh_skips_when_busy() {
    let mut app = app();
    let agent = agent_with_distinct_registries();
    app.view = View::Plan;
    app.persona.active_persona = crate::agent::ActivePersona::Builtin(AgentMode::Planning);
    app.latest_context_report = Some(context_report());

    app.reduce(AppAction::Core(CoreAction::SetTaskState(
        TaskState::Running,
    )));
    sync_agent_mode_and_refresh(&mut app, agent.clone()).await;

    let stored = app
        .latest_context_report
        .as_ref()
        .expect("pre-existing report should be untouched");
    assert_eq!(
        stored.budget_tokens, 120_000,
        "report should be the unchanged pre-existing value"
    );
}

fn snapshot_agent() -> Arc<Mutex<Agent>> {
    let fixture = TestFixture::new();
    let context = crate::context::ProjectContextSnapshot {
        environment: "## Environment\n- cwd: /x".to_string(),
        volatile_state: String::new(),
        steering_files: Vec::new(),
        repo_map: String::new(),
        skills_index: String::new(),
        smol_skills_index: String::new(),
        agents_index: String::new(),
        memory_index: String::new(),
        stale_read_advisory: String::new(),
        peer_status: String::new(),
    };
    Arc::new(Mutex::new(
        Agent::builder(
            Box::new(CompleteProvider),
            Arc::new(ToolRegistry::new()),
            Arc::new(ToolRegistry::new()),
            fixture.read_tracker.clone(),
            fixture.project_root.clone(),
        )
        .project_context_snapshot(context)
        .build()
        .expect("snapshot agent should build"),
    ))
}

const TEST_REPO_MAP: &str = "## Repository map\nsrc/lib.rs\n  fn entry";

// F2 regression: a map stashed from `RepoMapReady` must land in the agent at a
// turn-start site, before the run task takes the lock — not only from the idle
// poll — so turn 1's cacheable prefix already includes it.
#[tokio::test]
async fn repo_map_injector_applies_stashed_map_at_turn_start() {
    let agent = snapshot_agent();
    let before = agent.lock().await.context_report().cacheable_prefix_tokens;
    let mut injector = empty_repo_map_injector();
    injector.stash(TEST_REPO_MAP.to_string());

    let report = injector.apply_before_turn(&agent).await;

    let report = report.expect("a stashed map should apply and refresh the report");
    assert!(
        report.cacheable_prefix_tokens > before,
        "the applied map should enlarge the cacheable prefix"
    );
    assert!(
        injector.apply_before_turn(&agent).await.is_none(),
        "later turn-starts skip the already-applied map"
    );
}

// F2: the very first turn bound-waits for an in-flight build, so a submit that
// beats the async tree walk still gets the map before the first request.
#[tokio::test]
async fn repo_map_injector_first_turn_waits_for_inflight_build() {
    let agent = snapshot_agent();
    let before = agent.lock().await.context_report().cacheable_prefix_tokens;
    let (sender, receiver) = tokio::sync::watch::channel(None);
    let mut injector = RepoMapInjector::new(receiver);
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(20)).await;
        let _ = sender.send(Some(TEST_REPO_MAP.to_string()));
    });

    let report = injector.apply_before_turn(&agent).await;

    let report = report.expect("the bounded wait should pick up the finished build");
    assert!(report.cacheable_prefix_tokens > before);
}

// F2: a build slower than the bound must not stall the first turn; the map
// applies later (one prefix shift, as before the drain existed). Pays the real
// 750ms bound once — tokio's test-util (paused time) is not enabled.
#[tokio::test]
async fn repo_map_injector_proceeds_without_map_when_build_is_slow() {
    let agent = snapshot_agent();
    let (sender, receiver) = tokio::sync::watch::channel(None);
    let mut injector = RepoMapInjector::new(receiver);

    assert!(
        injector.apply_before_turn(&agent).await.is_none(),
        "a still-running build must not block the turn past the bound"
    );

    // The build finishes later; the next idle poll applies it.
    let _ = sender.send(Some(TEST_REPO_MAP.to_string()));
    injector.stash(TEST_REPO_MAP.to_string());
    assert!(
        injector.try_apply_when_idle(&agent).is_some(),
        "the late map still applies from the idle poll"
    );
}

// F2: a repo with no map (empty build result) resolves the watch so the first
// turn neither waits nor applies anything.
#[tokio::test]
async fn repo_map_injector_skips_empty_map() {
    let agent = snapshot_agent();
    let before = agent.lock().await.context_report().cacheable_prefix_tokens;
    let mut injector = empty_repo_map_injector();

    assert!(injector.apply_before_turn(&agent).await.is_none());
    assert_eq!(
        agent.lock().await.context_report().cacheable_prefix_tokens,
        before,
        "an empty map must not touch the system message"
    );
}
