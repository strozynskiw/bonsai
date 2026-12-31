use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use tokio::sync::{Mutex, Notify};
use tokio_util::sync::CancellationToken;

use super::controller::{Controller, SessionFactory, SessionRuntime};
use crate::interaction::InteractionService;
use crate::output::SharedSink;
use crate::provider::{Provider, ProviderFactory, ProviderMetadata, StreamedResponse};
use crate::runtime::RuntimeCore;
use crate::storage::{SessionId, SessionRunSelection, SessionStatus};

/// Drain budget for controller teardown in these tests. The controller's own
/// steps (worker join, background-task and terminal stop) each allow five
/// seconds, so a five-second outer budget can expire on a loaded CI runner even
/// when the session drains correctly.
const DRAIN_BUDGET: Duration = Duration::from_secs(20);

/// Deadline for observing asynchronous controller state. These waits assert
/// that a state is reached, never how fast: a machine running the suite beside
/// another build can take tens of seconds to get there.
const STATE_WAIT: Duration = Duration::from_secs(60);

#[derive(Default)]
struct Mock {
    calls: AtomicUsize,
    /// Provider calls that ended because the run's cancellation token fired.
    cancelled: AtomicUsize,
    immediate: AtomicBool,
    fail_next: AtomicBool,
    ignore_cancel: AtomicBool,
    late_tool_call: AtomicBool,
    probe_edit: AtomicBool,
    advertised: std::sync::Mutex<Vec<Vec<String>>>,
    first_wait_task: std::sync::Mutex<Option<String>>,
    release: Notify,
    requests: std::sync::Mutex<Vec<String>>,
}

struct MockProvider(Arc<Mock>);

#[async_trait]
impl crate::provider::test_utils::ScriptedProvider for MockProvider {
    async fn stream(
        &self,
        messages: &[async_openai::types::chat::ChatCompletionRequestMessage],
        tools: &[async_openai::types::chat::ChatCompletionTool],
        cancel: CancellationToken,
        sink: SharedSink,
    ) -> crate::provider::ProviderResult<StreamedResponse> {
        let goal_active = tools
            .iter()
            .any(|tool| tool.function.name == "goal_complete");
        let claimed = messages.iter().any(|message| match message {
            async_openai::types::chat::ChatCompletionRequestMessage::Assistant(message) => {
                message.tool_calls.as_ref().is_some_and(|calls| {
                    calls.iter().any(|call| matches!(
                    call,
                    async_openai::types::chat::ChatCompletionMessageToolCalls::Function(call)
                        if call.function.name == "goal_complete"
                ))
                })
            }
            _ => false,
        });
        self.0
            .requests
            .lock()
            .unwrap()
            .push(serde_json::to_string(messages).unwrap());
        self.0
            .advertised
            .lock()
            .unwrap()
            .push(tools.iter().map(|t| t.function.name.clone()).collect());
        let call = self.0.calls.fetch_add(1, Ordering::SeqCst);
        if self.0.fail_next.swap(false, Ordering::SeqCst) {
            return Err(crate::provider::ProviderFailure::Configuration {
                message:
                    "private-diagnostic-marker /private/provider/config <script>inert</script>"
                        .into(),
            });
        }
        if self.0.ignore_cancel.load(Ordering::SeqCst) {
            self.0.release.notified().await;
        } else if !self.0.immediate.load(Ordering::SeqCst) && !(goal_active && claimed) {
            tokio::select! {
                () = self.0.release.notified() => {},
                () = cancel.cancelled() => {
                    self.0.cancelled.fetch_add(1, Ordering::SeqCst);
                    return Ok(StreamedResponse::interrupted());
                }
            }
        }
        sink.assistant_delta("Test answer.");
        sink.assistant_done();
        Ok(StreamedResponse {
            content: "Test answer.".into(),
            tool_calls: if self.0.probe_edit.swap(false, Ordering::SeqCst) {
                vec![crate::provider::ToolCall {
                    id: "review-probe".into(),
                    name: "write".into(),
                    arguments: r#"{"path":"review-probe.txt","content":"unexpected"}"#.into(),
                }]
            } else if call == 0 && self.0.first_wait_task.lock().unwrap().is_some() {
                let task = self.0.first_wait_task.lock().unwrap().clone().unwrap();
                vec![crate::provider::ToolCall {
                    id: "wait-call".into(),
                    name: "tasks".into(),
                    arguments: serde_json::json!({"action":"wait", "task_id":task}).to_string(),
                }]
            } else if self.0.late_tool_call.load(Ordering::SeqCst) {
                vec![crate::provider::ToolCall {
                    id: "late-call".into(),
                    name: "bash".into(),
                    arguments: r#"{"command":"touch late-marker"}"#.into(),
                }]
            } else if goal_active && !claimed {
                vec![crate::provider::ToolCall {
                    id: "goal-complete".into(),
                    name: "goal_complete".into(),
                    arguments: r#"{"evidence":"The requested explanation was provided."}"#.into(),
                }]
            } else {
                Vec::new()
            },
            terminal: crate::provider::StreamTerminal::Completed(
                crate::provider::FinishReason::Stop,
            ),
            usage: Some(crate::provider::TokenUsage {
                prompt_tokens: 10,
                completion_tokens: 3,
                input_cache: None,
            }),
            ..StreamedResponse::default()
        })
    }
}

struct MockFactory(Arc<Mock>);
#[async_trait]
impl ProviderFactory for MockFactory {
    fn metadata(&self) -> &ProviderMetadata {
        crate::provider::metadata_for("opencode").unwrap()
    }
    fn build_target(
        &self,
        _: &crate::session::ProviderSession,
        _: &crate::model_catalog::RunTarget,
    ) -> Box<dyn Provider> {
        Box::new(MockProvider(self.0.clone()))
    }
    fn is_authorized(&self, _: &crate::session::ProviderSession) -> bool {
        true
    }
    async fn list_available_models(
        &self,
        _: &crate::session::ProviderSession,
    ) -> anyhow::Result<crate::model_catalog::LiveModelAvailability> {
        Ok(crate::model_catalog::LiveModelAvailability::from_remote_ids(Vec::new()))
    }
}

#[derive(Default)]
struct Handles {
    interaction: Option<Arc<InteractionService>>,
    background: Option<Arc<crate::background::BackgroundTaskRegistry>>,
    subagents: Option<Arc<crate::subagent::SubagentRegistry>>,
    plan: Option<crate::plan::SharedPlanStore>,
    todos: Option<crate::todo::SharedTodoStore>,
    goal: Option<crate::goal::GoalService>,
}

struct Factory {
    runtime: SessionRuntime,
    builds: AtomicUsize,
    handles: Mutex<Handles>,
}
#[async_trait]
impl SessionFactory for Factory {
    async fn build(
        &self,
        summary: &crate::storage::SessionSummary,
        interaction: Arc<InteractionService>,
        active: crate::tool::SharedActiveSessionId,
        execution_root: &std::path::Path,
    ) -> anyhow::Result<RuntimeCore> {
        self.builds.fetch_add(1, Ordering::SeqCst);
        let core = self
            .runtime
            .build(summary, interaction.clone(), active, execution_root)
            .await?;
        *self.handles.lock().await = Handles {
            interaction: Some(interaction),
            background: Some(core.background_tasks.clone()),
            subagents: Some(core.subagents.clone()),
            plan: Some(core.plan_store.clone()),
            todos: Some(core.todo_store.clone()),
            goal: Some(core.agent.goal.clone()),
        };
        Ok(core)
    }

    async fn install_model(
        &self,
        summary: &crate::storage::SessionSummary,
        core: &mut RuntimeCore,
    ) -> anyhow::Result<()> {
        self.runtime.install_model(summary, core).await
    }
}

#[tokio::test]
async fn server_catalog_fixtures_do_not_share_metadata_or_refresh_failures() {
    let a = Fixture::new().await;
    let first = &a.factory.runtime.catalog;
    first.replace_models_dev_metadata(Default::default());
    first.record_models_dev_refresh_failure(
        &crate::model_catalog::CatalogError::EmptyModelsDevResponse,
    );
    assert_eq!(first.models_dev_revision(), 1);
    assert!(first.models_dev_refresh_notice().is_some());

    let b = Fixture::new().await;
    let next = &b.factory.runtime.catalog;
    assert_eq!(next.models_dev_revision(), 0);
    assert!(next.models_dev_refresh_notice().is_none());
    assert!(!next.has_catalog_home_dir());
    assert!(next.trusted_project_root().is_none());
}

#[tokio::test]
async fn session_runtime_restores_reasoning_without_changing_shared_defaults() -> anyhow::Result<()>
{
    use crate::provider::{ProviderRegistry, ReasoningSelection};
    let f = Fixture::new().await;
    let mut summary = f.db.storage.session_summary(f.id).await?.unwrap();
    let Fixture {
        controller,
        mut factory,
        ..
    } = f;
    drop(controller);
    let runtime = &mut Arc::get_mut(&mut factory).unwrap().runtime;
    runtime.registry = Arc::new(ProviderRegistry::from_catalog(&runtime.catalog));
    runtime.session.ensure_provider("codex");
    runtime.session.set_current_kind_id("codex");
    let canonical = "openai/gpt-5.5";
    runtime
        .session
        .session_mut("codex")
        .store_model_reasoning(canonical, ReasoningSelection::Low);
    runtime.session.record_mode_model("coding", None);
    summary.provider_id = "codex".into();
    for (model, reasoning) in [
        ("gpt-5.5", ReasoningSelection::High),
        (canonical, ReasoningSelection::Low),
    ] {
        summary.model = model.into();
        summary.reasoning = reasoning;
        let session = runtime.session_for(&summary).await?;
        let target = crate::model_resolution::run_target_for_current_model_with_catalog(
            &runtime.registry,
            &session,
            Some(&runtime.catalog),
        );
        assert_eq!(target.reasoning, reasoning);
        assert_eq!(
            session.current_session().model_reasoning[canonical],
            reasoning
        );
        assert!(session.mode_model("coding").is_none());
    }
    assert_eq!(
        runtime.session.current_session().model_reasoning[canonical],
        ReasoningSelection::Low
    );
    assert!(runtime.session.mode_model("coding").is_some());
    Ok(())
}

mod api_tests;
#[cfg(unix)]
mod checkpoint_tests;
mod pool_tests;

/// Parse the embedded TOML once. Every server still owns its mutable catalog.
fn fixture_catalog() -> Arc<crate::model_catalog::ModelCatalog> {
    use crate::model_catalog::{CatalogSpec, ModelCatalog, load_builtin_catalog};

    static BUILTIN: std::sync::LazyLock<CatalogSpec> =
        std::sync::LazyLock::new(|| load_builtin_catalog().expect("parse built-in catalog"));
    Arc::new(ModelCatalog::from_spec(BUILTIN.clone()))
}

struct Fixture {
    db: crate::storage::test_utils::TestStorage,
    controller: Controller,
    factory: Arc<Factory>,
    mock: Arc<Mock>,
    id: SessionId,
    selection: SessionRunSelection,
}

impl Fixture {
    async fn new() -> Self {
        Self::with_budget(crate::run_budget::RunBudget::default()).await
    }

    async fn with_budget(budget: crate::run_budget::RunBudget) -> Self {
        Self::with_storage(crate::storage::test_utils::TestStorage::new().await, budget).await
    }

    async fn with_storage(
        db: crate::storage::test_utils::TestStorage,
        budget: crate::run_budget::RunBudget,
    ) -> Self {
        let mock = Arc::new(Mock::default());
        let catalog = fixture_catalog();
        let registry = Arc::new(crate::provider::ProviderRegistry::new(vec![Arc::new(
            MockFactory(mock.clone()),
        )]));
        let mut session = crate::session::SessionStore::default();
        session.ensure_provider("opencode");
        session.session_mut("opencode").api_key = "mock-key".into();
        session.set_current_kind_id("opencode");
        let model = session.session_mut("opencode").model.clone();
        let id = db.start_session_with("opencode", &model).await;
        db.storage
            .mark_session_status(id, SessionStatus::Interrupted)
            .await
            .unwrap();
        let project = db.storage.ensure_project(db.project_path()).await.unwrap();
        let trust = crate::workspace_trust::WorkspaceTrustGate::load(db.storage.clone(), project)
            .await
            .unwrap();
        let factory = Arc::new(Factory {
            runtime: SessionRuntime {
                root: db.project_path().canonicalize().unwrap(),
                storage: db.storage.clone(),
                catalog,
                registry,
                session,
                connections: None,
                budget,
                autonomy: crate::yolo::YoloMode::new(),
                autonomy_scope: super::controller::AutonomyScope::PerSession,
                trust,
            },
            builds: AtomicUsize::new(0),
            handles: Mutex::new(Handles::default()),
        });
        let controller =
            Controller::new(db.project_path(), db.storage.clone(), factory.clone()).unwrap();
        let selection = SessionRunSelection {
            provider_id: "opencode".into(),
            model,
            reasoning: Default::default(),
        };
        Self {
            db,
            controller,
            factory,
            mock,
            id,
            selection,
        }
    }
    async fn resume(&self) {
        self.controller
            .resume(self.id, &self.selection)
            .await
            .unwrap();
    }
    async fn wait_calls(&self, n: usize) {
        tokio::time::timeout(STATE_WAIT, async {
            while self.mock.calls.load(Ordering::SeqCst) < n {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
    }
    async fn wait_idle(&self) {
        tokio::time::timeout(STATE_WAIT, async {
            loop {
                let (snapshot, _) = self.controller.snapshot().await.unwrap();
                assert!(snapshot.failure.is_none(), "{:?}", snapshot);
                if snapshot.state == "idle" {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
    }
}

#[tokio::test]
async fn resume_does_not_run_model_and_live_claim_is_rejected() {
    let f = Fixture::new().await;
    f.resume().await;
    assert_eq!(f.mock.calls.load(Ordering::SeqCst), 0);
    assert_eq!(
        f.db.storage
            .claim_session_for_resume(f.db.project_path(), f.id)
            .await
            .unwrap(),
        crate::storage::ResumeSessionOutcome::Live
    );
    f.controller.shutdown(DRAIN_BUDGET).await.unwrap();
}

#[tokio::test]
async fn resume_reattaches_and_pauses_durable_goal_without_running_it() {
    let f = Fixture::new().await;
    let goal = crate::goal::GoalService::default();
    goal.bind(f.db.storage.clone(), f.id).await.unwrap();
    let original = goal.set("Implement the requested feature").await.unwrap();

    f.resume().await;
    let restored = f.factory.handles.lock().await.goal.clone().unwrap();
    let record = restored.snapshot().await.unwrap();
    assert_eq!(record.id, original.id);
    assert_eq!(record.objective, original.objective);
    assert_eq!(record.state, crate::goal::GoalState::Paused);
    assert!(!restored.automatic_work_allowed().await);
    assert_eq!(f.mock.calls.load(Ordering::SeqCst), 0);
    assert_eq!(
        f.db.storage
            .current_goal(f.id)
            .await
            .unwrap()
            .unwrap()
            .state,
        crate::goal::GoalState::Paused
    );
    f.controller.shutdown(DRAIN_BUDGET).await.unwrap();
}

#[tokio::test]
async fn goal_snapshot_and_events_preserve_every_transition_in_order() {
    let f = Fixture::new().await;
    f.resume().await;
    let service = f.factory.handles.lock().await.goal.clone().unwrap();
    let (snapshot, mut events, sink) = f.controller.subscribe_stream().await.unwrap();
    assert!(snapshot.goal.is_none());
    let goal = service.set("First objective").await.unwrap();
    service
        .transition(
            &goal.id,
            crate::goal::GoalState::Paused,
            Some("Paused by user"),
        )
        .await
        .unwrap();
    let replacement = service.set("Second objective").await.unwrap();
    service.clear().await.unwrap();
    let (after, _, _) = f.controller.subscribe_stream().await.unwrap();
    assert!(after.goal.is_none());
    let mut changes = Vec::new();
    while let Ok(event) = events.try_recv() {
        if let super::sink::SessionEvent::Goal(goal) = event.event {
            changes.push((event.sequence, goal));
        }
    }
    assert_eq!(changes.len(), 4);
    assert!(changes.windows(2).all(|pair| pair[0].0 < pair[1].0));
    assert_eq!(changes[0].1.as_ref().unwrap().id, goal.id);
    assert_eq!(
        changes[1].1.as_ref().unwrap().state,
        crate::goal::GoalState::Paused
    );
    assert_eq!(changes[2].1.as_ref().unwrap().id, replacement.id);
    assert!(changes[3].1.is_none());
    let replay = sink.replay(snapshot.watermark, after.watermark).unwrap();
    assert_eq!(
        replay
            .iter()
            .filter(|event| matches!(event.event, super::sink::SessionEvent::Goal(_)))
            .count(),
        4
    );
    assert_eq!(f.mock.calls.load(Ordering::SeqCst), 0);
    f.controller.shutdown(DRAIN_BUDGET).await.unwrap();
}

#[tokio::test]
async fn fallback_title_names_the_first_answer_without_another_request() {
    let f = Fixture::new().await;
    f.resume().await;
    f.mock.immediate.store(true, Ordering::SeqCst);
    for (number, prompt) in ["Please explain cart.rs, then summarize", "What about fees?"]
        .iter()
        .enumerate()
    {
        f.controller
            .message(f.id, &format!("title-{number}"), prompt)
            .await
            .unwrap();
        f.wait_idle().await;
        assert_eq!(f.mock.calls.load(Ordering::SeqCst), number + 1);
        assert_eq!(
            f.db.storage
                .session_summary(f.id)
                .await
                .unwrap()
                .unwrap()
                .summary,
            "explain cart.rs"
        );
    }
    f.controller.shutdown(DRAIN_BUDGET).await.unwrap();
}

#[tokio::test]
async fn goal_launch_titles_use_the_objective_without_renaming_other_prompts() {
    const START: &str = "Start working on the current goal.";
    let objective = "Explain  the\n parser";
    for (goal, prompt, previous, expected) in [
        (Some(objective), START, None, "Explain the parser"),
        (Some(objective), "Show the input", None, "Show the input"),
        (None, START, None, START),
        (Some(objective), START, Some("My parser"), "My parser"),
    ] {
        let f = Fixture::new().await;
        f.resume().await;
        if let Some(text) = goal {
            let service = f.factory.handles.lock().await.goal.clone().unwrap();
            service.set(text).await.unwrap();
        }
        if let Some(title) = previous {
            f.db.storage.set_session_summary(f.id, title).await.unwrap();
        }
        f.mock.immediate.store(true, Ordering::SeqCst);
        for (request, text) in [("launch", prompt), ("followup", "Hello")] {
            f.controller.message(f.id, request, text).await.unwrap();
            f.wait_idle().await;
            let stored = f.db.storage.session_summary(f.id).await.unwrap().unwrap();
            assert_eq!(stored.summary, expected, "{request} with goal {goal:?}");
        }
        f.controller.shutdown(DRAIN_BUDGET).await.unwrap();
    }
}

#[tokio::test]
async fn active_goal_owns_server_task_and_persists_run_timing() {
    let f = Fixture::new().await;
    f.resume().await;
    let service = f.factory.handles.lock().await.goal.clone().unwrap();
    let goal = service.set("Explain the implementation").await.unwrap();
    let generation = service.active_run_lease().await.unwrap();
    f.controller
        .message(f.id, "goal-message", "Explain the implementation")
        .await
        .unwrap();
    f.wait_calls(1).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    f.mock.release.notify_one();
    f.wait_idle().await;
    let task = f.db.storage.latest_task_run(f.id).await.unwrap().unwrap();
    assert_eq!(task.goal_id, goal.id);
    assert_eq!(task.goal, goal.objective);
    let timing =
        f.db.storage
            .task_run_timing(task.id)
            .await
            .unwrap()
            .unwrap();
    assert!(timing.wall_ms > 0, "{timing:?}");
    assert_eq!(
        f.db.storage
            .goal_elapsed_ms(f.id, &goal.id, None)
            .await
            .unwrap(),
        timing.wall_ms as u64
    );
    assert_eq!(
        service.snapshot().await.unwrap().state,
        crate::goal::GoalState::Complete
    );
    assert!(generation.is_invalidated());
    f.mock.immediate.store(true, Ordering::SeqCst);
    f.controller
        .message(f.id, "after-goal", "Hello")
        .await
        .unwrap();
    f.wait_idle().await;
    assert!(
        !f.mock
            .advertised
            .lock()
            .unwrap()
            .last()
            .unwrap()
            .iter()
            .any(|name| name == "goal_complete")
    );
    f.controller.shutdown(DRAIN_BUDGET).await.unwrap();
}

#[tokio::test]
async fn interrupted_server_goal_is_paused_after_the_run_settles() {
    let f = Fixture::new().await;
    f.resume().await;
    let service = f.factory.handles.lock().await.goal.clone().unwrap();
    service.set("Explain the implementation").await.unwrap();
    f.controller
        .message(f.id, "interrupt-goal", "Explain it")
        .await
        .unwrap();
    f.wait_calls(1).await;
    assert_eq!(
        service.snapshot().await.unwrap().state,
        crate::goal::GoalState::Active
    );
    f.controller.interrupt(f.id).await.unwrap();
    f.wait_idle().await;
    assert_eq!(
        service.snapshot().await.unwrap().state,
        crate::goal::GoalState::Paused
    );
    f.controller.shutdown(DRAIN_BUDGET).await.unwrap();
}

#[tokio::test]
async fn replacing_goal_cancels_old_run_and_preserves_its_identity() {
    use super::controller::GoalControl;
    let f = Fixture::new().await;
    f.resume().await;
    let old = f
        .controller
        .control_goal(f.id, GoalControl::Set("Explain the first feature".into()))
        .await
        .unwrap()
        .unwrap();
    f.controller
        .message(f.id, "first-goal-run", "Explain it")
        .await
        .unwrap();
    f.wait_calls(1).await;
    let next = f
        .controller
        .control_goal(f.id, GoalControl::Set("Explain the second feature".into()))
        .await
        .unwrap()
        .unwrap();
    assert_ne!(old.id, next.id);
    f.wait_idle().await;
    let task = f.db.storage.latest_task_run(f.id).await.unwrap().unwrap();
    assert_eq!(task.goal_id, old.id);
    assert_eq!(task.outcome, Some(crate::storage::TaskOutcome::Superseded));
    let current = f.db.storage.current_goal(f.id).await.unwrap().unwrap();
    assert_eq!(current.id, next.id);
    assert_eq!(current.state, crate::goal::GoalState::Active);
    assert_eq!(f.mock.calls.load(Ordering::SeqCst), 1);
    f.controller.shutdown(DRAIN_BUDGET).await.unwrap();
}

#[tokio::test]
async fn replacement_does_not_reuse_a_slot_before_the_old_run_stops() {
    use super::controller::GoalControl;
    let f = Fixture::new().await;
    f.mock.ignore_cancel.store(true, Ordering::SeqCst);
    f.mock.late_tool_call.store(true, Ordering::SeqCst);
    f.resume().await;
    let first = f
        .controller
        .control_goal(f.id, GoalControl::Set("Explain the first feature".into()))
        .await
        .unwrap()
        .unwrap();
    let (_, mut events) = f.controller.subscribe().await.unwrap();
    f.controller
        .message(f.id, "old-run", "Explain it")
        .await
        .unwrap();
    f.wait_calls(1).await;
    let replacement = tokio::time::timeout(
        Duration::from_secs(2),
        f.controller
            .control_goal(f.id, GoalControl::Set("Explain the second feature".into())),
    )
    .await
    .unwrap()
    .unwrap()
    .unwrap();
    assert_ne!(first.id, replacement.id);
    assert!(
        f.controller
            .message(f.id, "premature-run", "Continue")
            .await
            .is_err()
    );
    assert_eq!(f.mock.calls.load(Ordering::SeqCst), 1);
    f.mock.release.notify_one();
    f.wait_idle().await;
    while let Ok(event) = events.try_recv() {
        assert!(
            !matches!(event.event, super::sink::SessionEvent::ToolStarted {ref call,..} if call.id == "late-call"),
            "late provider tool call executed after cancellation"
        );
    }
    assert!(!f.db.project_path().join("late-marker").exists());
    let old_task = f.db.storage.latest_task_run(f.id).await.unwrap().unwrap();
    assert_eq!(old_task.goal_id, first.id);
    assert_eq!(
        old_task.outcome,
        Some(crate::storage::TaskOutcome::Superseded)
    );
    let current = f.db.storage.current_goal(f.id).await.unwrap().unwrap();
    assert_eq!(current.id, replacement.id);
    assert_eq!(current.state, crate::goal::GoalState::Active);
    f.controller.shutdown(DRAIN_BUDGET).await.unwrap();
}

#[test]
fn server_goal_terminal_states_follow_the_classified_evidence() {
    use crate::completion_report::CompletionStatus as C;
    use crate::goal::GoalState as G;
    use crate::run_budget::RunBudgetExhaustion as B;
    assert_eq!(
        crate::goal::terminal_from_completion(C::Interrupted, None)
            .1
            .as_deref(),
        Some(crate::goal::FOREGROUND_INTERRUPTED)
    );
    assert_eq!(
        crate::goal::terminal_from_completion(C::Unverified, None).0,
        G::Paused
    );
    assert_eq!(
        crate::goal::terminal_from_completion(C::BudgetExhausted, Some(B::ProviderQuota)).0,
        G::UsageLimited
    );
    assert_eq!(
        crate::goal::terminal_from_completion(C::BudgetExhausted, Some(B::MaxTurns { limit: 1 })).0,
        G::BudgetLimited
    );
}

#[tokio::test]
async fn acp_busy_goal_rejects_prompt_and_retiring_worker_allows_new_run() {
    let f = Fixture::new().await;
    f.resume().await;
    f.controller
        .control_goal(
            f.id,
            super::controller::GoalControl::Set("Explain the feature".into()),
        )
        .await
        .unwrap();
    let first = f
        .controller
        .message(f.id, "goal", "Explain the feature")
        .await
        .unwrap();
    f.wait_calls(1).await;

    let err = crate::acp::admit_idle(&f.controller, f.id, "busy", "New request")
        .await
        .unwrap_err();
    assert_eq!(err.code, agent_client_protocol::ErrorCode::INVALID_REQUEST);
    assert!(
        f.controller
            .subscribe()
            .await
            .unwrap()
            .0
            .queued_followups
            .is_empty()
    );
    assert!(
        f.db.storage
            .server_command(f.id, "busy", "New request")
            .await
            .unwrap()
            .is_none()
    );

    // An editor prompts again once the run has announced its end. The worker
    // may still own the session then, which `admit_idle` tolerates.
    let (_, mut events) = f.controller.subscribe().await.unwrap();
    f.mock.release.notify_one();
    tokio::time::timeout(STATE_WAIT, async {
        loop {
            if let super::sink::SessionEvent::Lifecycle { run_id, state } =
                events.recv().await.unwrap().event
                && run_id.as_ref() == Some(&first.run_id)
                && state != "running"
            {
                break;
            }
        }
    })
    .await
    .unwrap();
    let next = crate::acp::admit_idle(&f.controller, f.id, "next", "Next request")
        .await
        .unwrap();
    assert_ne!(next.run_id, first.run_id);
    f.wait_calls(2).await;
    f.mock.release.notify_one();
    f.wait_idle().await;
    f.controller.shutdown(DRAIN_BUDGET).await.unwrap();
}

#[tokio::test]
async fn goal_followups_are_delivered_once_and_recorded_in_order() {
    use super::controller::GoalControl;
    let f = Fixture::new().await;
    f.resume().await;
    f.controller
        .control_goal(f.id, GoalControl::Set("Explain the feature".into()))
        .await
        .unwrap();
    let (_, mut events) = f.controller.subscribe().await.unwrap();
    let first = f
        .controller
        .message(f.id, "first", "Initial request")
        .await
        .unwrap();
    f.wait_calls(1).await;
    // The same admission lock covers idempotency, goal queues and ACP.
    use super::controller::{MessageIntent, SessionBusy};
    let idle = |request, text| {
        f.controller
            .admit_message(f.id, request, text, MessageIntent::IdleOnly, Vec::new())
    };
    assert_eq!(idle("first", "Initial request").await.unwrap(), first);
    assert!(
        !idle("first", "Different text")
            .await
            .unwrap_err()
            .is::<SessionBusy>()
    );
    assert!(
        idle("editor", "Independent prompt")
            .await
            .unwrap_err()
            .is::<SessionBusy>()
    );
    let second = f
        .controller
        .message(f.id, "second", "Include edge cases")
        .await
        .unwrap();
    let third = f
        .controller
        .message(f.id, "third", "Keep it concise")
        .await
        .unwrap();
    assert_eq!(first.run_id, second.run_id);
    assert_eq!(first.run_id, third.run_id);
    let (queued, _) = f.controller.subscribe().await.unwrap();
    assert_eq!(queued.queued_followups, vec!["second", "third"]);
    assert_eq!(queued.transcript.iter().filter(|item| matches!(item, crate::protocol::TranscriptItem::FollowUpMessage(message) if message.state == crate::protocol::FollowUpState::Queued)).count(), 2);
    assert_eq!(
        f.controller
            .message(f.id, "second", "Include edge cases")
            .await
            .unwrap(),
        second
    );
    assert!(
        f.controller
            .message(f.id, "second", "different")
            .await
            .is_err()
    );
    f.mock.release.notify_one();
    f.wait_calls(2).await;
    let requests = f.mock.requests.lock().unwrap().clone();
    let second_request = &requests[1];
    assert!(
        second_request.find("Include edge cases").unwrap()
            < second_request.find("Keep it concise").unwrap()
    );
    f.mock.release.notify_one();
    f.wait_idle().await;
    let saved =
        f.db.storage
            .load_session_snapshot(f.id)
            .await
            .unwrap()
            .unwrap();
    assert_eq!(saved.transcript.iter().filter(|item| matches!(item, crate::protocol::TranscriptItem::FollowUpMessage(message) if message.state == crate::protocol::FollowUpState::Delivered)).count(), 2);
    for (request, prompt) in [
        ("second", "Include edge cases"),
        ("third", "Keep it concise"),
    ] {
        assert_eq!(
            f.db.storage
                .server_command(f.id, request, prompt)
                .await
                .unwrap()
                .unwrap()
                .state,
            "finished"
        );
    }
    let mut deliveries = Vec::new();
    while let Ok(event) = events.try_recv() {
        if let super::sink::SessionEvent::MessageDelivery {
            request_id, state, ..
        } = event.event
        {
            deliveries.push((request_id, state));
        }
    }
    assert_eq!(
        deliveries,
        vec![
            ("second".into(), "delivered".into()),
            ("third".into(), "delivered".into())
        ]
    );
    f.controller.shutdown(DRAIN_BUDGET).await.unwrap();
}

#[tokio::test]
async fn goal_followup_wakes_a_parked_background_wait() {
    use super::controller::GoalControl;
    let f = Fixture::new().await;
    f.mock.immediate.store(true, Ordering::SeqCst);
    f.resume().await;
    f.controller
        .control_goal(f.id, GoalControl::Set("Inspect the running task".into()))
        .await
        .unwrap();
    let background = f.factory.handles.lock().await.background.clone().unwrap();
    let child = background
        .start(
            &crate::util::shell::model_shell(),
            "exec sleep 120",
            f.db.project_path(),
            180,
        )
        .await
        .unwrap();
    *f.mock.first_wait_task.lock().unwrap() = Some(child.id.clone());
    let (_, mut events) = f.controller.subscribe().await.unwrap();
    f.controller
        .message(f.id, "first", "Wait for the task")
        .await
        .unwrap();
    tokio::time::timeout(STATE_WAIT, async {
        loop {
            if matches!(events.recv().await.unwrap().event, super::sink::SessionEvent::ToolResult { id, .. } if id == "wait-call") {
                break;
            }
        }
    }).await.unwrap();
    assert_eq!(f.mock.calls.load(Ordering::SeqCst), 1);
    f.controller
        .message(f.id, "followup", "Stop waiting and summarize now")
        .await
        .unwrap();
    f.wait_calls(2).await;
    let requests = f.mock.requests.lock().unwrap().clone();
    assert!(requests[1].contains("Stop waiting and summarize now"));
    f.wait_idle().await;
    assert_eq!(
        f.db.storage
            .server_command(f.id, "followup", "Stop waiting and summarize now")
            .await
            .unwrap()
            .unwrap()
            .state,
        "finished"
    );
    f.controller.shutdown(DRAIN_BUDGET).await.unwrap();
}

#[tokio::test]
async fn goal_followup_not_delivered_before_interrupt_is_interrupted() {
    use super::controller::GoalControl;
    let f = Fixture::new().await;
    f.resume().await;
    f.controller
        .control_goal(f.id, GoalControl::Set("Explain the feature".into()))
        .await
        .unwrap();
    let (_, mut events) = f.controller.subscribe().await.unwrap();
    f.controller
        .message(f.id, "first", "Initial request")
        .await
        .unwrap();
    f.wait_calls(1).await;
    f.controller
        .message(f.id, "second", "Do not lose this")
        .await
        .unwrap();
    f.controller.interrupt(f.id).await.unwrap();
    f.wait_idle().await;
    let command =
        f.db.storage
            .server_command(f.id, "second", "Do not lose this")
            .await
            .unwrap()
            .unwrap();
    assert_eq!(command.state, "interrupted");
    let (_, sink) = f.controller.snapshot().await.unwrap();
    assert!(sink.transcript().iter().any(|item| matches!(item, crate::protocol::TranscriptItem::FollowUpMessage(message) if message.text == "Do not lose this" && message.state == crate::protocol::FollowUpState::Interrupted)));
    assert!(
        f.mock
            .requests
            .lock()
            .unwrap()
            .iter()
            .all(|request| !request.contains("Do not lose this"))
    );
    let mut interrupted = false;
    while let Ok(event) = events.try_recv() {
        if let super::sink::SessionEvent::MessageDelivery {
            request_id, state, ..
        } = event.event
        {
            interrupted |= request_id == "second" && state == "interrupted";
        }
    }
    assert!(interrupted);
    f.controller.shutdown(DRAIN_BUDGET).await.unwrap();
}

#[tokio::test]
async fn idle_release_and_prompt_admission_have_one_winner() {
    // Model switching and eviction both use release_idle. Poll both calls
    // against a held FIFO mutex to force each ordering without a timer race.
    for release_first in [true, false] {
        let f = Fixture::new().await;
        f.resume().await;
        let guard = f.controller.hold_admission_for_test().await;
        let mut release = std::pin::pin!(f.controller.release_idle());
        let mut prompt = std::pin::pin!(f.controller.message(f.id, "one", "Hello"));
        if release_first {
            assert!(futures::poll!(&mut release).is_pending());
            assert!(futures::poll!(&mut prompt).is_pending());
        } else {
            assert!(futures::poll!(&mut prompt).is_pending());
            assert!(futures::poll!(&mut release).is_pending());
        }
        drop(guard);
        let (released, admitted) = tokio::join!(release, prompt);
        if release_first {
            released.unwrap();
            assert!(admitted.is_err());
            assert_eq!(f.mock.calls.load(Ordering::SeqCst), 0);
        } else {
            admitted.unwrap();
            assert!(released.is_err());
            f.wait_calls(1).await;
            f.mock.release.notify_one();
            f.wait_idle().await;
            assert_eq!(f.mock.cancelled.load(Ordering::SeqCst), 0);
        }
        f.controller.shutdown(DRAIN_BUDGET).await.unwrap();
    }
}

#[tokio::test]
async fn concurrent_messages_deduplicate_and_conflict_without_queue() {
    let f = Fixture::new().await;
    f.resume().await;
    let (a, b) = tokio::join!(
        f.controller.message(f.id, "same", "Hello"),
        f.controller.message(f.id, "same", "Hello")
    );
    assert_eq!(a.unwrap().run_id, b.unwrap().run_id);
    f.wait_calls(1).await;
    assert!(
        f.controller
            .message(f.id, "same", "Different")
            .await
            .is_err()
    );
    assert!(
        f.controller
            .message(f.id, "another", "Hello")
            .await
            .is_err()
    );
    tokio::time::timeout(Duration::from_secs(1), f.controller.interrupt(f.id))
        .await
        .unwrap()
        .unwrap();
    f.wait_idle().await;
    assert_eq!(f.mock.calls.load(Ordering::SeqCst), 1);
    f.controller.shutdown(DRAIN_BUDGET).await.unwrap();
}

#[tokio::test]
async fn repeated_turns_reuse_runtime_and_persist_transcript() {
    let f = Fixture::new().await;
    f.mock.immediate.store(true, Ordering::SeqCst);
    f.resume().await;
    f.controller.message(f.id, "one", "Hello").await.unwrap();
    f.wait_idle().await;
    f.controller
        .message(f.id, "two", "Another question")
        .await
        .unwrap();
    f.wait_idle().await;
    assert_eq!(f.factory.builds.load(Ordering::SeqCst), 1);
    let saved =
        f.db.storage
            .load_runtime_session_snapshot(f.id)
            .await
            .unwrap()
            .unwrap();
    assert_eq!(
        saved
            .transcript
            .iter()
            .filter(|i| matches!(i, crate::protocol::TranscriptItem::UserMessage { .. }))
            .count(),
        2
    );
    assert_eq!(
        saved
            .transcript
            .iter()
            .filter(|i| matches!(i, crate::protocol::TranscriptItem::CompletionReport(_)))
            .count(),
        2
    );
    assert_eq!(f.mock.calls.load(Ordering::SeqCst), 2);
    assert_eq!(
        saved.summary.status,
        crate::storage::SessionStatus::Completed
    );
    f.controller.shutdown(DRAIN_BUDGET).await.unwrap();
    let after_unload =
        f.db.storage
            .load_runtime_session_snapshot(f.id)
            .await
            .unwrap()
            .unwrap();
    assert_eq!(
        after_unload.summary.status,
        crate::storage::SessionStatus::Completed
    );
}

#[tokio::test]
async fn slot_retained_for_background_children_and_switch_requires_drain() {
    let f = Fixture::new().await;
    f.resume().await;
    let second = f.controller.create(&f.selection).await.unwrap();
    let background = f.factory.handles.lock().await.background.clone().unwrap();
    let child = background
        .start(
            &crate::util::shell::model_shell(),
            "sleep 30",
            f.db.project_path(),
            60,
        )
        .await
        .unwrap();
    assert!(f.controller.resume(second, &f.selection).await.is_err());
    assert!(f.controller.release_idle().await.is_err());
    assert_eq!(f.mock.calls.load(Ordering::SeqCst), 0);
    f.controller.release(DRAIN_BUDGET).await.unwrap();
    assert!(
        background
            .snapshot(&child.id)
            .await
            .unwrap()
            .status
            .is_finished()
    );
    f.controller.resume(second, &f.selection).await.unwrap();
    f.controller.shutdown(DRAIN_BUDGET).await.unwrap();
}

#[tokio::test]
async fn approval_is_responsive_correlated_and_consumed_once() {
    use crate::interaction::{InteractionOutcome, InteractionRequest, PermissionDecision};
    let f = Fixture::new().await;
    f.resume().await;
    let command = f.controller.message(f.id, "one", "Hello").await.unwrap();
    f.wait_calls(1).await;
    let interaction = f.factory.handles.lock().await.interaction.clone().unwrap();
    let waiter = tokio::spawn(async move {
        interaction
            .request(|request_id| InteractionRequest::Permission {
                scope: crate::interaction::ApprovalScope::ExactCommand,
                request_id,
                command: "test command".into(),
                origin: None,
            })
            .await
    });
    let request = tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            let (snapshot, _) = f.controller.snapshot().await.unwrap();
            if let Some(InteractionRequest::Permission { request_id, .. }) =
                snapshot.pending.first()
            {
                break *request_id;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert!(
        f.controller
            .respond(
                f.id,
                "old-run",
                request,
                InteractionOutcome::Permission(PermissionDecision::AllowOnce)
            )
            .await
            .is_err()
    );
    assert!(
        f.controller
            .respond(
                f.id,
                &command.run_id,
                request,
                InteractionOutcome::Question(None)
            )
            .await
            .is_err()
    );
    tokio::time::timeout(
        Duration::from_secs(1),
        f.controller.respond(
            f.id,
            &command.run_id,
            request,
            InteractionOutcome::Permission(PermissionDecision::AllowOnce),
        ),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(matches!(
        waiter.await.unwrap().unwrap(),
        InteractionOutcome::Permission(PermissionDecision::AllowOnce)
    ));
    assert!(
        f.controller
            .respond(
                f.id,
                &command.run_id,
                request,
                InteractionOutcome::Permission(PermissionDecision::AllowOnce)
            )
            .await
            .is_err()
    );
    f.controller.interrupt(f.id).await.unwrap();
    f.wait_idle().await;
    f.controller.shutdown(DRAIN_BUDGET).await.unwrap();
}

#[tokio::test]
async fn stale_heartbeat_cannot_steal_os_owned_session() {
    let f = Fixture::new().await;
    f.resume().await;
    f.db.storage
        .set_session_heartbeat_for_tests(f.id, 0)
        .await
        .unwrap();
    assert_eq!(
        f.db.storage
            .claim_session_for_resume(f.db.project_path(), f.id)
            .await
            .unwrap(),
        crate::storage::ResumeSessionOutcome::Live
    );
    let other =
        Controller::new(f.db.project_path(), f.db.storage.clone(), f.factory.clone()).unwrap();
    assert!(other.resume(f.id, &f.selection).await.is_err());
    f.controller.release(DRAIN_BUDGET).await.unwrap();
    other.resume(f.id, &f.selection).await.unwrap();
    other.shutdown(DRAIN_BUDGET).await.unwrap();
}

#[tokio::test]
async fn timed_out_shutdown_and_drop_keep_claim_until_execution_settles() {
    let f = Fixture::new().await;
    f.mock.ignore_cancel.store(true, Ordering::SeqCst);
    f.resume().await;
    f.controller.message(f.id, "one", "Hello").await.unwrap();
    f.wait_calls(1).await;
    assert!(
        f.controller
            .shutdown(Duration::from_millis(1))
            .await
            .is_err()
    );
    let Fixture {
        controller,
        db,
        mock,
        ..
    } = f;
    drop(controller);
    db.storage
        .set_session_heartbeat_for_tests(SessionId::from_raw(1), 0)
        .await
        .unwrap();
    assert!(
        db.storage
            .try_session_owner(SessionId::from_raw(1))
            .unwrap()
            .is_none()
    );
    mock.release.notify_one();
    tokio::time::timeout(STATE_WAIT, async {
        loop {
            if db
                .storage
                .try_session_owner(SessionId::from_raw(1))
                .unwrap()
                .is_some()
            {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
}

async fn failure_pool(f: &Fixture) -> sqlx::SqlitePool {
    sqlx::SqlitePool::connect_with(
        sqlx::sqlite::SqliteConnectOptions::new().filename(f.db.temp_dir.path().join("bonsai.db")),
    )
    .await
    .unwrap()
}

async fn wait_failed(f: &Fixture) {
    tokio::time::timeout(STATE_WAIT, async {
        loop {
            let (state, _) = f.controller.snapshot().await.unwrap();
            if state.state == "failed" {
                assert!(state.failure.is_some());
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn admission_failure_never_starts_execution() {
    let f = Fixture::new().await;
    f.resume().await;
    let pool = failure_pool(&f).await;
    sqlx::query("CREATE TRIGGER fail_admission BEFORE INSERT ON server_commands BEGIN SELECT RAISE(FAIL, 'admission unavailable'); END")
        .execute(&pool).await.unwrap();
    assert!(f.controller.message(f.id, "one", "Hello").await.is_err());
    let error = crate::acp::admit_idle(&f.controller, f.id, "editor", "Hello")
        .await
        .unwrap_err();
    assert_eq!(error.code, agent_client_protocol::ErrorCode::INTERNAL_ERROR);
    assert!(error.message.contains("admission unavailable"), "{error:?}");
    assert_eq!(f.mock.calls.load(Ordering::SeqCst), 0);
    assert!(
        f.db.storage
            .server_command(f.id, "one", "Hello")
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(f.controller.snapshot().await.unwrap().0.state, "idle");
    // Teardown is not this test's subject, and asserting it here is what made
    // this test the most common CI failure in the repository: a storage hiccup
    // while writing the final snapshot unwrapped into a panic. That path is
    // covered deterministically by `failed_final_snapshot_still_shuts_down`,
    // which injects the write failure through a trigger.
    let _ = f.controller.shutdown(DRAIN_BUDGET).await;
}

/// Teardown bookkeeping is best effort: a storage failure while writing the
/// final snapshot must not fail the drain, because a retained slot makes the
/// controller un-shutdownable — every retry replays the same failing write.
/// The last committed snapshot stays as the durable state and the interrupted
/// status is still recorded.
#[tokio::test]
async fn failed_final_snapshot_still_shuts_down() {
    let f = Fixture::new().await;
    f.resume().await;
    let before =
        f.db.storage
            .load_runtime_session_snapshot(f.id)
            .await
            .unwrap();
    let pool = failure_pool(&f).await;
    sqlx::query("CREATE TRIGGER fail_transcript_rewrite BEFORE DELETE ON messages BEGIN SELECT RAISE(FAIL, 'transcript unavailable'); END")
        .execute(&pool)
        .await
        .unwrap();
    f.controller.shutdown(DRAIN_BUDGET).await.unwrap();
    assert_eq!(
        f.db.storage
            .session_summary(f.id)
            .await
            .unwrap()
            .unwrap()
            .status,
        SessionStatus::Interrupted,
        "a failed final snapshot suppressed the interrupted status"
    );
    let after =
        f.db.storage
            .load_runtime_session_snapshot(f.id)
            .await
            .unwrap();
    assert_eq!(
        serde_json::to_value(before.map(|snapshot| snapshot.transcript)).unwrap(),
        serde_json::to_value(after.map(|snapshot| snapshot.transcript)).unwrap(),
        "a failed final snapshot changed the committed transcript"
    );
}

#[tokio::test]
async fn failed_terminal_bookkeeping_preserves_committed_report_without_publication() {
    for table in ["task_runs", "server_commands", "server_artifacts"] {
        let f = Fixture::new().await;
        f.resume().await;
        let goal = f.factory.handles.lock().await.goal.clone().unwrap();
        goal.set("Explain the implementation").await.unwrap();
        let (_, mut events) = f.controller.subscribe().await.unwrap();
        f.controller.message(f.id, "one", "Hello").await.unwrap();
        f.wait_calls(1).await;
        let pool = failure_pool(&f).await;
        sqlx::query(match table {
            "server_artifacts" => "CREATE TRIGGER fail_terminal BEFORE INSERT ON server_artifacts BEGIN SELECT RAISE(FAIL, 'publication unavailable'); END",
            "task_runs" => "CREATE TRIGGER fail_terminal BEFORE UPDATE ON task_runs BEGIN SELECT RAISE(FAIL, 'terminal unavailable'); END",
            "server_commands" => "CREATE TRIGGER fail_terminal BEFORE UPDATE ON server_commands BEGIN SELECT RAISE(FAIL, 'terminal unavailable'); END",
            _ => unreachable!("fixed test table"),
        })
            .execute(&pool).await.unwrap();
        f.mock.release.notify_one();
        wait_failed(&f).await;
        if table == "server_artifacts" {
            let directory = f.db.storage.home_dir().join("server-artifacts");
            assert_eq!(std::fs::read_dir(directory).unwrap().count(), 0);
        }
        assert_eq!(
            goal.snapshot().await.unwrap().state,
            crate::goal::GoalState::Blocked
        );
        let before =
            f.db.storage
                .load_runtime_session_snapshot(f.id)
                .await
                .unwrap()
                .unwrap();
        assert_eq!(
            before
                .transcript
                .iter()
                .filter(|item| matches!(item, crate::protocol::TranscriptItem::CompletionReport(_)))
                .count(),
            1,
            "{table}"
        );
        while let Ok(event) = events.try_recv() {
            assert!(
                !matches!(event.event, super::sink::SessionEvent::Completion(_)),
                "terminal evidence was published before bookkeeping committed"
            );
            assert!(
                !matches!(event.event, super::sink::SessionEvent::Goal(Some(ref record)) if record.state == crate::goal::GoalState::Complete),
                "goal completed before bookkeeping committed"
            );
        }
        assert!(f.controller.message(f.id, "two", "Again").await.is_err());
        assert!(f.controller.release_idle().await.is_err());
        f.controller.release(DRAIN_BUDGET).await.unwrap();
        let after =
            f.db.storage
                .load_runtime_session_snapshot(f.id)
                .await
                .unwrap()
                .unwrap();
        assert_eq!(
            serde_json::to_value(&after.transcript).unwrap(),
            serde_json::to_value(&before.transcript).unwrap(),
            "release overwrote committed evidence after {table} failure"
        );
    }
}

#[tokio::test]
async fn failed_completion_snapshot_keeps_original_error_if_task_write_fails() {
    let f = Fixture::new().await;
    f.resume().await;
    let command = f.controller.message(f.id, "one", "Hello").await.unwrap();
    f.wait_calls(1).await;
    let task = f.db.storage.active_task_run(f.id).await.unwrap().unwrap();
    let pool = failure_pool(&f).await;
    // RAISE(FAIL) keeps the trigger's diagnostic insert. This lets us verify
    // that the fallback ran once even though it could not close the task.
    for trigger in [
        "CREATE TABLE failed_attempts(task_id INTEGER)",
        "CREATE TRIGGER reject_snapshot BEFORE INSERT ON transcript_blocks
         BEGIN SELECT RAISE(ABORT, 'private-snapshot-marker'); END",
        "CREATE TRIGGER reject_failure BEFORE UPDATE OF outcome ON task_runs
         WHEN NEW.outcome = 'failed' BEGIN
           INSERT INTO failed_attempts VALUES (new.id);
           SELECT RAISE(FAIL, 'private-fallback-marker');
         END",
    ] {
        sqlx::query(trigger).execute(&pool).await.unwrap();
    }
    f.mock.release.notify_one();
    wait_failed(&f).await;
    let attempts: Vec<i64> = sqlx::query_scalar("SELECT task_id FROM failed_attempts")
        .fetch_all(&pool)
        .await
        .unwrap();
    assert_eq!(attempts, [task.id.as_i64()]);
    let (snapshot, _) = f.controller.subscribe().await.unwrap();
    let primary = snapshot.control.failure.as_deref().unwrap();
    assert!(primary.contains("private-snapshot-marker"));
    assert!(!primary.contains("private-fallback-marker"));
    let public = super::contract::snapshot(&snapshot, 0, 100);
    assert_eq!(public["failure"], "execution_failed");
    let body = public.to_string();
    assert!(!body.contains("private-snapshot-marker"));
    assert!(!body.contains("private-fallback-marker"));
    let replay = f.controller.message(f.id, "one", "Hello").await.unwrap();
    assert_eq!(replay, command);
    assert_eq!(f.mock.calls.load(Ordering::SeqCst), 1);
    assert!(f.controller.release_idle().await.is_err());
    f.controller.shutdown(DRAIN_BUDGET).await.unwrap();
}

#[tokio::test]
async fn snapshot_failure_never_publishes_completion_or_finishes_command() {
    let f = Fixture::new().await;
    f.resume().await;
    let (_, mut events) = f.controller.subscribe().await.unwrap();
    f.controller.message(f.id, "one", "Hello").await.unwrap();
    f.wait_calls(1).await;
    let pool = failure_pool(&f).await;
    sqlx::query("CREATE TRIGGER fail_snapshot BEFORE INSERT ON transcript_blocks BEGIN SELECT RAISE(FAIL, 'snapshot unavailable'); END")
        .execute(&pool).await.unwrap();
    f.mock.release.notify_one();
    wait_failed(&f).await;
    assert_eq!(
        f.db.storage
            .server_command(f.id, "one", "Hello")
            .await
            .unwrap()
            .unwrap()
            .state,
        "accepted"
    );
    while let Ok(event) = events.try_recv() {
        assert!(!matches!(
            event.event,
            super::sink::SessionEvent::Completion(_)
        ));
    }
    f.controller.release(DRAIN_BUDGET).await.unwrap();
}

#[test]
fn snapshot_plus_events_reconstructs_user_and_assistant_transcript() {
    use super::sink::{SessionEvent, SessionSink};
    use crate::output::OutputSink;
    use crate::protocol::TranscriptItem;

    let sink = SessionSink::new(vec![TranscriptItem::UserMessage {
        text: "Earlier message".into(),
    }]);
    sink.assistant_delta("Earlier response");
    sink.assistant_done();
    let (watermark, mut reconstructed, mut events) = sink.subscribe();

    sink.user_message("Nowa wiadomość\nfrom another client");
    sink.assistant_delta("First ");
    sink.assistant_delta("response");
    sink.assistant_done();
    sink.user_message("Next message");
    sink.assistant_delta("Still streaming");
    let (fresh_watermark, fresh_transcript, _) = sink.subscribe();

    // A client applies only the public events, not the sink's recorder logic.
    let mut assistant = String::new();
    for sequence in watermark + 1..=fresh_watermark {
        let event = events.try_recv().unwrap();
        assert_eq!(event.sequence, sequence);
        match event.event {
            SessionEvent::UserMessage(text) => {
                assert!(assistant.is_empty(), "previous response must be complete");
                reconstructed.push(TranscriptItem::UserMessage { text });
            }
            SessionEvent::AssistantDelta(text) => assistant.push_str(&text),
            SessionEvent::AssistantDone => {
                reconstructed.push(TranscriptItem::AssistantMessage {
                    text: std::mem::take(&mut assistant),
                });
            }
            event => panic!("unexpected event {event:?}"),
        }
    }
    if !assistant.is_empty() {
        reconstructed.push(TranscriptItem::AssistantMessage { text: assistant });
    }
    assert_eq!(
        serde_json::to_value(reconstructed).unwrap(),
        serde_json::to_value(fresh_transcript).unwrap(),
    );
}

#[test]
fn image_queue_bytes_are_released_when_followups_reach_the_engine() {
    use crate::output::OutputSink;
    let sink = super::sink::SessionSink::new(Vec::new());
    sink.begin_followups("images");
    let image = crate::protocol::ImageReference {
        id: "a".repeat(64),
        name: "screen.png".into(),
        mime_type: "image/png".into(),
        byte_len: 5 * 1024 * 1024,
        width: 10,
        height: 10,
    };
    assert!(sink.register_followup(
        "images",
        0,
        "first",
        "Inspect",
        std::slice::from_ref(&image)
    ));
    assert_eq!(sink.queued_image_bytes(), image.byte_len);
    sink.queued_user_message_sent(0, "Inspect");
    assert_eq!(sink.queued_image_bytes(), 0);
    let message = sink
        .transcript()
        .into_iter()
        .find_map(|entry| match entry {
            crate::protocol::TranscriptItem::FollowUpMessage(message) => Some(message),
            _ => None,
        })
        .unwrap();
    assert_eq!(message.images.as_slice(), std::slice::from_ref(&image));
    assert_eq!(message.state, crate::protocol::FollowUpState::Delivered);
    let event = super::contract::event(&super::sink::SessionEvent::FollowUpDelivered(message));
    assert_eq!(event["images"][0]["id"], image.id);
}

#[test]
fn followup_delivery_is_invocation_owned_and_cannot_arrive_after_close() {
    use crate::output::OutputSink;
    use crate::protocol::{FollowUpState, TranscriptItem};
    let sink = super::sink::SessionSink::new(Vec::new());
    sink.begin_followups("run-1");
    assert!(sink.register_followup("run-1", 0, "first", "Accepted text", &[]));
    assert!(sink.register_followup("run-1", 1, "second", "Accepted text", &[]));
    let snapshot = sink.subscribe_snapshot();
    assert_eq!(snapshot.queued_followups, vec!["first", "second"]);
    sink.queued_user_message_sent(0, "A callback cannot replace accepted text");
    sink.queued_user_message_sent(0, "duplicate");
    assert_eq!(
        sink.close_followups("run-1"),
        (vec!["first".into()], vec!["second".into()])
    );
    sink.queued_user_message_sent(1, "too late");
    let snapshot = sink.subscribe_snapshot();
    assert!(snapshot.queued_followups.is_empty());
    assert_eq!(snapshot.transcript.len(), 2);
    for (item, expected) in snapshot
        .transcript
        .iter()
        .zip([FollowUpState::Delivered, FollowUpState::Interrupted])
    {
        let TranscriptItem::FollowUpMessage(message) = item else {
            panic!("expected one follow-up row per request")
        };
        assert_eq!(message.text, "Accepted text");
        assert_eq!(message.state, expected);
    }
}

#[cfg(unix)]
#[test]
fn net_changes_in_live_events_prepend_pages_and_rewinds() {
    use super::{contract, sink::SessionSink};
    use crate::diff::build_file_diff;
    use crate::output::{OutputSink, ToolExecutionStatus::Succeeded};
    use crate::protocol::TranscriptItem;
    use serde_json::json;

    let sink = SessionSink::new(Vec::new());
    let mut previous = None;
    for (index, text) in ["a\nb\n", "A\nb\n", "A\nB\n"].into_iter().enumerate() {
        let id = index.to_string();
        sink.tool_started(&id, "write", "{}");
        let (_, _, mut events) = sink.subscribe();
        let file = build_file_diff("example.txt".into(), previous, text);
        sink.tool_finished_with_diff(&id, "edit", Succeeded, file);
        let event = contract::event(&events.try_recv().unwrap().event);
        let diff = &event["result"]["content"]["diff"];
        let history = sink.transcript();
        let saved = contract::transcript_item(history.last().unwrap());
        assert_eq!(diff, &saved["data"]["diff"]);
        if index > 0 {
            assert_eq!(diff["net"], json!({"added":2,"removed":0}));
            assert_eq!(diff["removed_lines"], 1);
        }
        previous = Some(text);
    }
    // The saved session keeps its raw receipts. Loading only its newest
    // entry must still account for edits before that page.
    let bytes = serde_json::to_string(&sink.transcript()).unwrap();
    assert!(!bytes.contains("\"net\""));
    let items: Vec<TranscriptItem> = serde_json::from_str(&bytes).unwrap();
    let restored = SessionSink::new(items.clone());
    let tail = restored.subscribe_window(|len| len - 1..len);
    let saved = contract::transcript_item(&tail.transcript[0]);
    assert_eq!(saved["data"]["diff"]["net"], json!({"added":2,"removed":0}));
    assert_eq!(
        saved["data"]["diff"],
        saved["data"]["tool_result"]["content"]["diff"]
    );
    restored.rewound(items[..1].to_vec());
    restored.tool_started("later", "edit", "{}");
    restored.tool_finished_with_diff(
        "later",
        "edit",
        Succeeded,
        build_file_diff("example.txt".into(), Some("a\nb\n"), "one\n"),
    );
    let history = restored.transcript();
    let saved = contract::transcript_item(history.last().unwrap());
    assert_eq!(saved["data"]["diff"]["net"], json!({"added":1,"removed":0}));
}

#[test]
fn tool_result_events_and_snapshots_share_the_recorded_timing() {
    use crate::output::{OutputSink, ToolExecutionStatus};
    use crate::protocol::TranscriptItem;
    for status in [
        ToolExecutionStatus::Succeeded,
        ToolExecutionStatus::Failed,
        ToolExecutionStatus::Interrupted,
    ] {
        let sink = super::sink::SessionSink::new(Vec::new());
        let (_, _, mut starts) = sink.subscribe();
        sink.tool_started("call", "bash", r#"{"command":"cargo test"}"#);
        let started = starts.try_recv().unwrap();
        let super::sink::SessionEvent::ToolStarted {
            timing: start_timing,
            ..
        } = &started.event
        else {
            panic!("expected a timed start")
        };
        assert_eq!(
            super::contract::event(&started.event)["timing"],
            serde_json::to_value(start_timing).unwrap()
        );
        let (_, _, mut events) = sink.subscribe();
        sink.tool_finished("call", "command output", status);
        let event = events.try_recv().unwrap();
        let super::sink::SessionEvent::ToolResult { timing, .. } = &event.event else {
            panic!("expected a timed result")
        };
        let TranscriptItem::ToolActivity(activity) = &sink.transcript()[0] else {
            panic!("expected a recorded tool")
        };
        assert_eq!(*timing, activity.timing);
        assert_eq!(timing.started_at_ms, start_timing.started_at_ms);
        assert!(timing.started_at_ms.is_some());
        assert!(timing.finished_at_ms.is_some());
        assert!(
            timing
                .legacy_duration_ms
                .is_some_and(|duration| duration >= 0)
        );
        assert_eq!(
            super::contract::event(&event.event)["timing"],
            super::contract::transcript_item(&TranscriptItem::ToolActivity(activity.clone()))["data"]
                ["timing"]
        );
        // A late preview or repeated finish cannot extend the measured call.
        sink.tool_output("call", "late preview");
        events.try_recv().unwrap();
        sink.tool_finished("call", "command output", status);
        let repeated = events.try_recv().unwrap();
        let super::sink::SessionEvent::ToolResult { timing: again, .. } = repeated.event else {
            panic!("expected repeated result")
        };
        assert_eq!(again, *timing);
    }
}

#[tokio::test]
async fn interrupted_tools_settle_before_completion_and_persist_the_same_evidence() {
    use crate::output::OutputSink;
    use crate::protocol::{ToolExecutionStatus, ToolStatus, TranscriptItem};
    let f = Fixture::new().await;
    f.resume().await;
    f.controller
        .message(f.id, "interrupt-tool", "Explain it")
        .await
        .unwrap();
    f.wait_calls(1).await;
    let (_, sink) = f.controller.snapshot().await.unwrap();
    let (_, _, mut events) = sink.subscribe();
    sink.tool_started("pending-call", "write", r#"{"path":"pending.txt"}"#);
    f.controller.interrupt(f.id).await.unwrap();
    f.wait_idle().await;
    let mut settled = 0;
    let mut completed = false;
    while let Ok(event) = events.try_recv() {
        match event.event {
            super::sink::SessionEvent::ToolResult { id, result, timing }
                if id == "pending-call" =>
            {
                assert!(
                    !completed,
                    "terminal tool evidence arrived after the completion report"
                );
                assert_eq!(result.status, ToolExecutionStatus::Interrupted);
                assert!(timing.finished_at_ms.is_some());
                settled += 1;
            }
            super::sink::SessionEvent::Completion(_) => completed = true,
            _ => {}
        }
    }
    assert_eq!(settled, 1);
    assert!(completed);
    let live = sink
        .transcript()
        .into_iter()
        .find_map(|item| match item {
            TranscriptItem::ToolActivity(tool) if tool.id == "pending-call" => Some(tool),
            _ => None,
        })
        .unwrap();
    assert_eq!(live.status, ToolStatus::Interrupted);
    assert!(live.timing.legacy_duration_ms.is_some());
    let saved =
        f.db.storage
            .load_session_snapshot(f.id)
            .await
            .unwrap()
            .unwrap();
    let saved = saved
        .transcript
        .into_iter()
        .find_map(|item| match item {
            TranscriptItem::ToolActivity(tool) if tool.id == "pending-call" => Some(tool),
            _ => None,
        })
        .unwrap();
    assert_eq!(
        serde_json::to_value(saved).unwrap(),
        serde_json::to_value(live).unwrap()
    );
    sink.settle_running_tools();
    assert!(events.try_recv().is_err(), "settlement must be idempotent");
    f.controller.shutdown(DRAIN_BUDGET).await.unwrap();
}

#[test]
fn sink_retracts_attempts_preserves_typed_results_and_orders_subscription() {
    use crate::output::{OutputSink, ToolExecutionStatus};
    let sink = super::sink::SessionSink::new(Vec::new());
    sink.assistant_delta("retained");
    sink.assistant_done();
    sink.attempt_started();
    sink.reasoning_delta("discarded reasoning");
    sink.assistant_delta("discarded response");
    sink.attempt_discarded();
    sink.tool_started("call", "read", "{}");
    sink.tool_output("call", "transient");
    let mut result =
        crate::protocol::ToolResult::legacy("full result".into(), ToolExecutionStatus::Succeeded);
    result.background_task_id = Some("background-id".into());
    sink.tool_result("call", result.clone());
    let (watermark, transcript, mut events) = sink.subscribe();
    let json = serde_json::to_string(&transcript).unwrap();
    assert!(json.contains("retained"));
    assert!(json.contains("background-id"));
    assert!(!json.contains("discarded response"));
    assert!(!json.contains("discarded reasoning"));
    sink.tool_result("call", result.clone());
    let event = events.try_recv().unwrap();
    assert_eq!(event.sequence, watermark + 1);
    match event.event {
        super::sink::SessionEvent::ToolResult { result: actual, .. } => {
            assert_eq!(
                serde_json::to_value(actual).unwrap(),
                serde_json::to_value(result).unwrap()
            );
        }
        event => panic!("unexpected event {event:?}"),
    }
}

#[test]
fn answer_drafts_are_live_never_recorded_and_settled_by_the_final_text() {
    use super::sink::SessionEvent;
    use crate::output::OutputSink;
    let sink = super::sink::SessionSink::new(Vec::new());
    let mut live = sink.subscribe_snapshot();
    assert_eq!(live.draft, None);
    sink.attempt_started();
    sink.assistant_draft("\n");
    sink.assistant_draft("Hel");
    // Within one screen refresh: kept for the next draft or the final text.
    sink.assistant_draft("lo");
    let mid = sink.subscribe_snapshot();
    assert_eq!(mid.draft.as_deref(), Some("\nHel"));
    assert!(
        mid.transcript.is_empty(),
        "a draft is not part of the record"
    );
    sink.assistant_delta("\nHello");
    sink.assistant_done();
    let settled = sink.subscribe_snapshot();
    assert_eq!(settled.draft, None);
    assert_eq!(settled.transcript.len(), 1);

    sink.assistant_draft("held back");
    sink.assistant_draft_withdrawn();
    sink.assistant_draft_withdrawn();
    sink.assistant_draft("stopped");
    sink.publish(SessionEvent::Lifecycle {
        run_id: None,
        state: "idle".into(),
    });
    assert_eq!(sink.subscribe_snapshot().draft, None);

    let mut kinds = Vec::new();
    while let Ok(event) = live.events.try_recv() {
        kinds.push(super::contract::event_kind(&event.event));
    }
    assert_eq!(
        kinds,
        [
            "attempt_started",
            "assistant_draft",
            "assistant_delta",
            "assistant_done",
            "assistant_draft",
            "assistant_draft_withdrawn",
            "assistant_draft",
            "lifecycle"
        ]
    );
}

#[test]
fn mid_attempt_subscription_keeps_the_absolute_boundary_and_orders_discard() {
    use crate::output::OutputSink;
    use crate::protocol::TranscriptItem;
    let sink = super::sink::SessionSink::new(vec![
        TranscriptItem::UserMessage {
            text: "Earlier request".into(),
        },
        TranscriptItem::AssistantMessage {
            text: "Earlier answer".into(),
        },
    ]);
    sink.attempt_started();
    sink.reasoning_delta("Withdraw this thought");
    sink.assistant_delta("Withdraw this answer");
    sink.tool_started("retained", "read", "{}");
    let mut snapshot = sink.subscribe_snapshot();
    assert_eq!(snapshot.attempt_start, Some(2));
    assert_eq!(snapshot.transcript.len(), 5);
    sink.attempt_discarded();
    let event = snapshot.events.try_recv().unwrap();
    assert_eq!(event.sequence, snapshot.watermark + 1);
    assert!(matches!(
        event.event,
        super::sink::SessionEvent::AttemptDiscarded
    ));
    let after = sink.subscribe_snapshot();
    assert_eq!(after.attempt_start, None);
    assert!(
        matches!(&after.transcript[1], TranscriptItem::AssistantMessage {text} if text == "Earlier answer")
    );
    assert!(
        matches!(&after.transcript[2], TranscriptItem::ToolActivity(tool) if tool.id == "retained")
    );
    assert_eq!(after.transcript.len(), 3);
    sink.attempt_started();
    sink.assistant_delta("Replacement");
    let retry = sink.subscribe_snapshot();
    assert_eq!(retry.attempt_start, Some(3));
    assert_eq!(retry.transcript.len(), 4);
    sink.publish(super::sink::SessionEvent::Lifecycle {
        run_id: None,
        state: "failed".into(),
    });
    assert_eq!(
        sink.subscribe_snapshot().attempt_start,
        None,
        "even a terminal path without a completion report closes the attempt"
    );
}

#[test]
fn progress_lines_are_transient_status_not_reasoning() {
    use crate::output::OutputSink;
    let sink = super::sink::SessionSink::new(Vec::new());
    let (_, _, mut events) = sink.subscribe();
    sink.thinking("Calling model");
    sink.reasoning_delta("real reasoning");
    sink.assistant_delta("answer");
    sink.assistant_done();
    assert!(matches!(
        events.try_recv().unwrap().event,
        super::sink::SessionEvent::Status(ref text) if text == "Calling model"
    ));
    assert!(matches!(
        events.try_recv().unwrap().event,
        super::sink::SessionEvent::ReasoningDelta(ref text) if text == "real reasoning"
    ));
    let json = serde_json::to_string(&sink.transcript()).unwrap();
    assert!(json.contains("real reasoning"));
    assert!(
        !json.contains("Calling model"),
        "progress is never persisted: {json}"
    );
}

#[test]
fn progress_and_durable_notices_have_separate_events_and_snapshot_evidence() {
    use crate::output::OutputSink;
    let sink = super::sink::SessionSink::new(Vec::new());
    let (_, _, mut events) = sink.subscribe();
    sink.transient_status("[transport error] retrying in 1s (attempt 1/3)");
    sink.status("Post-edit verification skipped: no checks are configured or detected.");
    let progress = events.try_recv().unwrap();
    let notice = events.try_recv().unwrap();
    assert!(matches!(
        progress.event,
        super::sink::SessionEvent::Status(_)
    ));
    assert!(matches!(notice.event, super::sink::SessionEvent::Notice(_)));
    let snapshot = sink.subscribe_snapshot();
    assert_eq!(
        snapshot.status.as_deref(),
        Some("[transport error] retrying in 1s (attempt 1/3)")
    );
    let json = serde_json::to_string(&snapshot.transcript).unwrap();
    assert!(!json.contains("retrying"));
    assert!(json.contains("Post-edit verification skipped"));
    assert_eq!(snapshot.transcript.len(), 1);
    sink.status("\u{1b}[31mWarning: Bearer synthetic-secret-never-publish\u{1b}[0m");
    let safe = serde_json::to_string(&sink.transcript()).unwrap();
    assert!(!safe.contains("synthetic-secret-never-publish"));
    assert!(safe.contains("Bearer [REDACTED]"));
    assert!(!safe.contains("\\u001b"));
}

#[tokio::test]
async fn heartbeat_failure_cancels_run_and_blocks_new_work() {
    let f = Fixture::new().await;
    f.resume().await;
    f.controller.message(f.id, "one", "Hello").await.unwrap();
    f.wait_calls(1).await;
    let pool = failure_pool(&f).await;
    sqlx::query("CREATE TRIGGER fail_heartbeat BEFORE UPDATE OF last_heartbeat_ms ON sessions BEGIN SELECT RAISE(FAIL, 'heartbeat unavailable'); END")
        .execute(&pool).await.unwrap();
    wait_failed(&f).await;
    assert!(f.controller.message(f.id, "two", "Again").await.is_err());
    assert!(f.db.storage.try_session_owner(f.id).unwrap().is_none());
    sqlx::query("DROP TRIGGER fail_heartbeat")
        .execute(&pool)
        .await
        .unwrap();
    f.controller.shutdown(DRAIN_BUDGET).await.unwrap();
}

#[tokio::test]
async fn bridge_forwards_every_interaction_and_interrupt_denies_pending_requests() {
    use crate::interaction::{
        InteractionOutcome as O, InteractionRequest as R, PermissionDecision as P,
    };
    let f = Fixture::new().await;
    f.resume().await;
    let run = f.controller.message(f.id, "one", "Hello").await.unwrap();
    f.wait_calls(1).await;
    let interaction = f.factory.handles.lock().await.interaction.clone().unwrap();
    let requests = [
        R::Permission {
            scope: crate::interaction::ApprovalScope::ExactCommand,
            request_id: 0,
            command: "command".into(),
            origin: None,
        },
        R::WebDomain {
            request_id: 0,
            url: "https://example.com".into(),
            host: "example.com".into(),
            redirected_from: None,
            origin: None,
        },
        R::ExtensionTool {
            request_id: 0,
            id: "mcp.test.tool".into(),
            server: "test".into(),
            capabilities: vec![],
            args_preview: "{}".into(),
        },
        R::HookTrust {
            request_id: 0,
            name: "test".into(),
            event: "PreToolUse".into(),
            action_kind: "shell".into(),
            action_preview: "command".into(),
        },
        R::SandboxEscalation {
            request_id: 0,
            command: "command".into(),
            origin: None,
            kind: crate::interaction::SandboxEscalationKind::SandboxOnly,
        },
        R::Question {
            request_id: 0,
            prompt: "Choose".into(),
            header: None,
            options: vec![],
            multiple: false,
            allow_custom: false,
            origin: None,
        },
    ];
    for template in requests {
        let interaction = interaction.clone();
        let waiter = tokio::spawn(async move {
            interaction
                .request(|id| {
                    let mut request = template;
                    match &mut request {
                        R::Permission { request_id, .. }
                        | R::WebDomain { request_id, .. }
                        | R::ExtensionTool { request_id, .. }
                        | R::HookTrust { request_id, .. }
                        | R::SandboxEscalation { request_id, .. }
                        | R::Question { request_id, .. } => *request_id = id,
                    }
                    request
                })
                .await
        });
        let request = tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                let (snapshot, _) = f.controller.subscribe().await.unwrap();
                if let Some(request) = snapshot.control.pending.first() {
                    break request.clone();
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        let (id, answer) = match request {
            R::SandboxEscalation { request_id, .. } => (
                request_id,
                O::SandboxEscalation(crate::interaction::EscalationDecision::Deny),
            ),
            R::Question { request_id, .. } => (request_id, O::Question(None)),
            R::Permission { request_id, .. }
            | R::WebDomain { request_id, .. }
            | R::ExtensionTool { request_id, .. }
            | R::HookTrust { request_id, .. } => (request_id, O::Permission(P::Deny)),
        };
        assert!(
            !waiter.is_finished(),
            "bridge must never grant unattended permission"
        );
        f.controller
            .respond(f.id, &run.run_id, id, answer)
            .await
            .unwrap();
        assert!(waiter.await.unwrap().is_ok());
    }
    f.controller.interrupt(f.id).await.unwrap();
    f.wait_idle().await;
    assert!(
        f.controller
            .subscribe()
            .await
            .unwrap()
            .0
            .control
            .pending
            .is_empty()
    );
    f.controller.shutdown(DRAIN_BUDGET).await.unwrap();
}

#[tokio::test]
async fn a_withdrawn_question_leaves_every_client() {
    use crate::interaction::InteractionRequest;
    let f = Fixture::new().await;
    f.resume().await;
    f.controller.message(f.id, "one", "Hello").await.unwrap();
    f.wait_calls(1).await;
    let interaction = f.factory.handles.lock().await.interaction.clone().unwrap();
    let withdraw = CancellationToken::new();
    let asked = tokio::spawn({
        let withdraw = withdraw.clone();
        async move {
            interaction
                .request_with_cancellation(
                    |request_id| InteractionRequest::Question {
                        request_id,
                        prompt: "Which branch?".into(),
                        header: None,
                        options: vec![],
                        multiple: false,
                        allow_custom: false,
                        origin: None,
                    },
                    withdraw,
                )
                .await
        }
    });
    let pending = async |count: usize| {
        tokio::time::timeout(Duration::from_secs(5), async {
            while f
                .controller
                .subscribe()
                .await
                .unwrap()
                .0
                .control
                .pending
                .len()
                != count
            {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
    };
    pending(1).await;
    withdraw.cancel();
    assert!(asked.await.unwrap().is_err());
    pending(0).await;
    f.controller.shutdown(DRAIN_BUDGET).await.unwrap();
}

#[tokio::test]
async fn domain_snapshot_retains_plan_guard_until_subscription() {
    let f = Fixture::new().await;
    f.resume().await;
    let handles = f.factory.handles.lock().await;
    let plan = handles.plan.clone().unwrap();
    let todos = handles.todos.clone().unwrap();
    drop(handles);
    let todo_guard = todos.lock().await;
    let mut subscribing = Box::pin(f.controller.subscribe());
    assert!(futures::poll!(&mut subscribing).is_pending());
    // The subscriber has captured the plan but is blocked on todos. An update
    // must not publish a newer plan before the subscription watermark is taken.
    assert!(plan.try_lock().is_err());
    drop(todo_guard);
    let (snapshot, mut events) = subscribing.await.unwrap();
    let (_, sink) = f.controller.snapshot().await.unwrap();
    let mut updated = plan.lock().await;
    updated.title = "updated after snapshot".into();
    updated.revision += 1;
    let mut updated_todos = todos.lock().await;
    updated_todos.set_todos(vec![crate::todo::TodoItem {
        content: "new task".into(),
        status: crate::todo::TodoStatus::Pending,
    }]);
    sink.domain_updated(&updated, updated_todos.todos());
    drop(updated_todos);
    drop(updated);
    let mut reconstructed_plan = snapshot.plan;
    let mut reconstructed_todos = snapshot.todos;
    while let Ok(event) = events.try_recv() {
        assert!(event.sequence > snapshot.watermark);
        match event.event {
            super::sink::SessionEvent::Plan(value) => reconstructed_plan = *value,
            super::sink::SessionEvent::Todos(value) => reconstructed_todos = value,
            _ => {}
        }
    }
    let (fresh, _) = f.controller.subscribe().await.unwrap();
    assert_eq!(
        serde_json::to_value(reconstructed_plan).unwrap(),
        serde_json::to_value(fresh.plan).unwrap()
    );
    assert_eq!(reconstructed_todos, fresh.todos);
    f.controller.shutdown(DRAIN_BUDGET).await.unwrap();
}

#[test]
fn domain_events_are_ordered_and_coalesced_without_another_ledger() {
    let sink = super::sink::SessionSink::new(Vec::new());
    let mut plan = crate::plan::PlanDoc::default();
    sink.domain_updated(&plan, &[]);
    let (watermark, _, mut events) = sink.subscribe();
    plan.title = "Plan".into();
    plan.revision += 1;
    let todos = vec![crate::todo::TodoItem {
        content: "Task".into(),
        status: crate::todo::TodoStatus::Pending,
    }];
    sink.domain_updated(&plan, &todos);
    let first = events.try_recv().unwrap();
    let second = events.try_recv().unwrap();
    assert_eq!(
        (first.sequence, second.sequence),
        (watermark + 1, watermark + 2)
    );
    assert!(
        matches!(first.event, super::sink::SessionEvent::Plan(ref value) if value.title == "Plan")
    );
    assert!(matches!(second.event, super::sink::SessionEvent::Todos(ref value) if value == &todos));
    sink.domain_updated(&plan, &todos);
    assert!(matches!(
        events.try_recv(),
        Err(tokio::sync::broadcast::error::TryRecvError::Empty)
    ));
}

#[tokio::test]
async fn usage_is_cumulative_across_turns_and_resume() {
    let f = Fixture::new().await;
    f.mock.immediate.store(true, Ordering::SeqCst);
    f.resume().await;
    for request in ["one", "two"] {
        f.controller.message(f.id, request, "Hello").await.unwrap();
        f.wait_idle().await;
    }
    let (snapshot, _) = f.controller.subscribe().await.unwrap();
    assert_eq!((snapshot.usage.0, snapshot.usage.1), (20, 6));
    f.controller.release(DRAIN_BUDGET).await.unwrap();
    f.resume().await;
    let (snapshot, _) = f.controller.subscribe().await.unwrap();
    assert_eq!((snapshot.usage.0, snapshot.usage.1), (20, 6));
    f.controller.message(f.id, "three", "Hello").await.unwrap();
    f.wait_idle().await;
    let (snapshot, _) = f.controller.subscribe().await.unwrap();
    assert_eq!((snapshot.usage.0, snapshot.usage.1), (30, 9));
    f.controller.shutdown(DRAIN_BUDGET).await.unwrap();
}

#[tokio::test]
async fn wall_time_budget_cancels_server_work_and_publishes_terminal_evidence() {
    let f = Fixture::with_budget(crate::run_budget::RunBudget {
        max_run_seconds: Some(1),
        ..Default::default()
    })
    .await;
    f.resume().await;
    let (_, mut events, _) = f.controller.subscribe_stream().await.unwrap();
    f.controller.message(f.id, "timed", "Hello").await.unwrap();
    // The one-second budget is armed when the turn starts, before the agent's
    // preflight, so where it lands depends on how fast this machine reaches
    // the provider: a loaded run can spend the whole second in preflight and
    // never call it. The mock never answers on its own, so the budget is the
    // only way the turn can end; the evidence must be the same either way.
    f.wait_idle().await;
    let calls = f.mock.calls.load(Ordering::SeqCst);
    assert!(
        calls <= 1,
        "a budget-cancelled turn must not retry: {calls}"
    );
    assert_eq!(
        f.mock.cancelled.load(Ordering::SeqCst),
        calls,
        "a provider call that started must end through cancellation"
    );
    let (snapshot, _) = f.controller.subscribe().await.unwrap();
    assert!(snapshot.control.pending.is_empty());
    let report = snapshot
        .transcript
        .iter()
        .find_map(|item| match item {
            crate::protocol::TranscriptItem::CompletionReport(report) => Some(report),
            _ => None,
        })
        .unwrap();
    assert_eq!(
        report.status,
        crate::completion_report::CompletionStatus::BudgetExhausted
    );
    assert_eq!(
        report.usage.budget_exhaustion,
        Some(crate::run_budget::RunBudgetExhaustion::RunTime { limit_seconds: 1 })
    );
    let mut completion_seen = false;
    while let Ok(event) = events.try_recv() {
        match event.event {
            super::sink::SessionEvent::Completion(report) => {
                assert_eq!(
                    report.usage.budget_exhaustion,
                    Some(crate::run_budget::RunBudgetExhaustion::RunTime { limit_seconds: 1 })
                );
                completion_seen = true;
            }
            super::sink::SessionEvent::Lifecycle { state, .. } if state == "idle" => {
                assert!(
                    completion_seen,
                    "idle must follow committed completion evidence"
                );
            }
            _ => {}
        }
    }
    assert!(completion_seen);
    f.controller.shutdown(DRAIN_BUDGET).await.unwrap();
}

#[tokio::test]
async fn session_turn_budget_survives_server_resume_without_another_provider_call() {
    let f = Fixture::with_budget(crate::run_budget::RunBudget {
        max_session_turns: Some(1),
        ..Default::default()
    })
    .await;
    f.mock.immediate.store(true, Ordering::SeqCst);
    f.resume().await;
    f.controller.message(f.id, "first", "Hello").await.unwrap();
    f.wait_idle().await;
    f.controller.release(DRAIN_BUDGET).await.unwrap();
    f.resume().await;
    f.controller
        .message(f.id, "second", "Hello again")
        .await
        .unwrap();
    f.wait_idle().await;
    assert_eq!(f.mock.calls.load(Ordering::SeqCst), 1);
    let (snapshot, _) = f.controller.subscribe().await.unwrap();
    let report = snapshot
        .transcript
        .iter()
        .rev()
        .find_map(|item| match item {
            crate::protocol::TranscriptItem::CompletionReport(report) => Some(report),
            _ => None,
        })
        .unwrap();
    assert_eq!(
        report.status,
        crate::completion_report::CompletionStatus::BudgetExhausted
    );
    assert_eq!(
        report.usage.budget_exhaustion,
        Some(crate::run_budget::RunBudgetExhaustion::SessionTurns { limit: 1, used: 1 })
    );
    f.controller.shutdown(DRAIN_BUDGET).await.unwrap();
}

#[tokio::test]
async fn forgetting_completed_server_session_removes_only_its_artifacts() {
    let f = Fixture::new().await;
    f.mock.immediate.store(true, Ordering::SeqCst);
    f.resume().await;
    f.controller.message(f.id, "one", "Hello").await.unwrap();
    f.wait_idle().await;
    f.controller.release(DRAIN_BUDGET).await.unwrap();
    let root = f.db.project_path().canonicalize().unwrap();
    let artifacts = super::artifacts::Artifacts::new(f.db.storage.home_dir()).unwrap();
    let records = artifacts
        .list(&f.db.storage, &root.to_string_lossy(), f.id.as_i64())
        .await
        .unwrap();
    assert_eq!(records.len(), 1);
    let other = f.controller.create(&f.selection).await.unwrap();
    f.controller.resume(other, &f.selection).await.unwrap();
    f.controller.message(other, "two", "Hello").await.unwrap();
    f.wait_idle().await;
    f.controller.release(DRAIN_BUDGET).await.unwrap();
    let other_records = artifacts
        .list(&f.db.storage, &root.to_string_lossy(), other.as_i64())
        .await
        .unwrap();
    assert_eq!(other_records.len(), 1);
    assert_eq!(
        f.db.storage.forget_session(&root, f.id).await.unwrap(),
        crate::storage::ForgetSessionOutcome::Forgotten
    );
    assert!(
        artifacts
            .list(&f.db.storage, &root.to_string_lossy(), f.id.as_i64())
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        !f.db
            .storage
            .home_dir()
            .join("server-artifacts")
            .join(&records[0].id)
            .exists()
    );
    assert!(
        artifacts
            .download(
                &f.db.storage,
                &root.to_string_lossy(),
                other.as_i64(),
                &other_records[0].id
            )
            .await
            .is_ok()
    );
    assert!(
        f.db.storage
            .load_runtime_session_snapshot(other)
            .await
            .unwrap()
            .is_some()
    );
    f.controller.shutdown(DRAIN_BUDGET).await.unwrap();
}

#[tokio::test]
async fn restart_marks_accepted_work_interrupted_without_reexecution() {
    let f = Fixture::new().await;
    f.db.storage
        .admit_server_command(f.id, "abandoned", "Hello", "old-run")
        .await
        .unwrap();
    f.resume().await;
    let retry = f
        .controller
        .message(f.id, "abandoned", "Hello")
        .await
        .unwrap();
    assert_eq!(retry.run_id, "old-run");
    assert_eq!(retry.state, "interrupted");
    assert_eq!(f.mock.calls.load(Ordering::SeqCst), 0);
    f.controller.shutdown(DRAIN_BUDGET).await.unwrap();
}
