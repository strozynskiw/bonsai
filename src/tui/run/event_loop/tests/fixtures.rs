//! Setup shared by the event loop tests.

use super::*;

pub(super) struct NullSink;

impl OutputSink for NullSink {}

pub(super) struct BlockingProvider;

#[async_trait]
impl crate::provider::test_utils::ScriptedProvider for BlockingProvider {
    async fn stream(
        &self,
        _messages: &[ChatCompletionRequestMessage],
        _tools: &[ChatCompletionTool],
        cancellation_token: tokio_util::sync::CancellationToken,
        _sink: SharedSink,
    ) -> crate::provider::ProviderResult<StreamedResponse> {
        cancellation_token.cancelled().await;
        Ok(StreamedResponse::interrupted())
    }
}

pub(super) struct CompleteProvider;

#[async_trait]
impl crate::provider::test_utils::ScriptedProvider for CompleteProvider {
    async fn stream(
        &self,
        _messages: &[ChatCompletionRequestMessage],
        _tools: &[ChatCompletionTool],
        _cancellation_token: tokio_util::sync::CancellationToken,
        _sink: SharedSink,
    ) -> crate::provider::ProviderResult<StreamedResponse> {
        Ok(StreamedResponse {
            content: "done".to_string(),
            tool_calls: vec![],
            terminal: crate::provider::StreamTerminal::Completed(
                crate::provider::FinishReason::Stop,
            ),
            usage: None,
            ..StreamedResponse::default()
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct RecordedProviderRequest {
    pub(super) original_prompt_count: usize,
    pub(super) provider_id: String,
    pub(super) model: String,
    pub(super) reasoning: ReasoningSelection,
    pub(super) context_window: Option<u32>,
    pub(super) conversation_cache_key: String,
}

pub(super) struct RecordingProviderFactory {
    pub(super) metadata: &'static ProviderMetadata,
    pub(super) requests: Arc<Mutex<Vec<RecordedProviderRequest>>>,
}

impl RecordingProviderFactory {
    pub(super) fn new(
        provider_id: &str,
        requests: Arc<Mutex<Vec<RecordedProviderRequest>>>,
    ) -> Self {
        Self {
            metadata: crate::provider::metadata_for(provider_id)
                .expect("recording provider metadata should exist"),
            requests,
        }
    }
}

#[async_trait]
impl ProviderFactory for RecordingProviderFactory {
    fn metadata(&self) -> &ProviderMetadata {
        self.metadata
    }

    fn build_target(
        &self,
        _session: &crate::session::ProviderSession,
        target: &crate::model_catalog::RunTarget,
    ) -> Box<dyn Provider> {
        Box::new(RecordingProvider {
            provider_id: self.metadata.id.to_string(),
            model: target.remote_model_id.to_string(),
            reasoning: target.reasoning,
            context_window: target.context_window,
            conversation_cache_key: String::new(),
            requests: self.requests.clone(),
        })
    }

    fn is_authorized(&self, _session: &crate::session::ProviderSession) -> bool {
        true
    }

    async fn list_available_models(
        &self,
        _session: &crate::session::ProviderSession,
    ) -> anyhow::Result<crate::model_catalog::LiveModelAvailability> {
        Ok(crate::model_catalog::LiveModelAvailability::from_remote_ids(Vec::new()))
    }
}

pub(super) struct RecordingProvider {
    pub(super) provider_id: String,
    pub(super) model: String,
    pub(super) reasoning: ReasoningSelection,
    pub(super) context_window: Option<u32>,
    pub(super) conversation_cache_key: String,
    pub(super) requests: Arc<Mutex<Vec<RecordedProviderRequest>>>,
}

#[async_trait]
impl Provider for RecordingProvider {
    async fn chat_stream_with_context(
        &self,
        messages: &[ChatCompletionRequestMessage],
        _tools: &[ChatCompletionTool],
        _options: crate::provider::ProviderRequestOptions,
        _context: &crate::provider::ProviderRequestContext,
        _cancellation_token: tokio_util::sync::CancellationToken,
        _sink: SharedSink,
    ) -> crate::provider::ProviderResult<StreamedResponse> {
        self.requests.lock().await.push(RecordedProviderRequest {
            original_prompt_count: serde_json::to_string(&messages)
                .unwrap()
                .matches("recorded retry request")
                .count(),
            provider_id: self.provider_id.clone(),
            model: self.model.clone(),
            reasoning: self.reasoning,
            context_window: self.context_window,
            conversation_cache_key: self.conversation_cache_key.clone(),
        });
        Ok(StreamedResponse {
            content: "done".to_string(),
            terminal: crate::provider::StreamTerminal::Completed(
                crate::provider::FinishReason::Stop,
            ),
            ..StreamedResponse::default()
        })
    }

    fn set_conversation_cache_key(&mut self, key: &str) {
        self.conversation_cache_key = key.to_string();
    }
}

pub(super) struct CapturingProvider {
    pub(super) requests: Arc<Mutex<Vec<Vec<String>>>>,
}

impl CapturingProvider {
    pub(super) fn new() -> (Self, Arc<Mutex<Vec<Vec<String>>>>) {
        let requests = Arc::new(Mutex::new(Vec::new()));
        (
            Self {
                requests: requests.clone(),
            },
            requests,
        )
    }
}

#[async_trait]
impl crate::provider::test_utils::ScriptedProvider for CapturingProvider {
    async fn stream(
        &self,
        messages: &[ChatCompletionRequestMessage],
        _tools: &[ChatCompletionTool],
        _cancellation_token: tokio_util::sync::CancellationToken,
        _sink: SharedSink,
    ) -> crate::provider::ProviderResult<StreamedResponse> {
        let user_messages = messages
            .iter()
            .filter(|message| matches!(message, ChatCompletionRequestMessage::User(_)))
            .map(message_content)
            .collect::<Vec<_>>();
        self.requests.lock().await.push(user_messages);
        Ok(StreamedResponse {
            content: "done".to_string(),
            tool_calls: vec![],
            terminal: crate::provider::StreamTerminal::Completed(
                crate::provider::FinishReason::Stop,
            ),
            usage: None,
            ..StreamedResponse::default()
        })
    }
}

pub(super) fn message_content(message: &ChatCompletionRequestMessage) -> String {
    let value = serde_json::to_value(message).unwrap_or(serde_json::Value::Null);
    value
        .get("content")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
        .to_string()
}

pub(super) fn app() -> AppState {
    AppState::new(
        "codex",
        "test-model".to_string(),
        "workspace".to_string(),
        None,
    )
}

pub(super) fn test_agent(provider: Box<dyn Provider>) -> Arc<Mutex<Agent>> {
    let fixture = TestFixture::new();
    test_agent_in_project(provider, &fixture)
}

pub(super) fn test_agent_in_project(
    provider: Box<dyn Provider>,
    fixture: &TestFixture,
) -> Arc<Mutex<Agent>> {
    Arc::new(Mutex::new(
        Agent::new(
            provider,
            Arc::new(ToolRegistry::new()),
            Arc::new(ToolRegistry::new()),
            fixture.read_tracker.clone(),
            String::new(),
            fixture.project_root.clone(),
        )
        .expect("test agent should build"),
    ))
}

pub(super) fn run_review_git(root: &std::path::Path, args: &[&str]) {
    let status = std::process::Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .status()
        .expect("review test git command should run");
    assert!(status.success(), "git command failed: {args:?}");
}

pub(super) fn init_review_repo(root: &std::path::Path) {
    run_review_git(root, &["init", "--quiet"]);
    run_review_git(root, &["config", "user.email", "test@example.com"]);
    run_review_git(root, &["config", "user.name", "Test"]);
    std::fs::write(root.join("review.rs"), "fn baseline() {}\n").unwrap();
    std::fs::write(root.join(".gitignore"), "bonsai.db*\n").unwrap();
    run_review_git(root, &["add", "review.rs", ".gitignore"]);
    run_review_git(root, &["commit", "--quiet", "-m", "baseline"]);
}

pub(super) fn sample_plan(title: &str) -> crate::plan::PlanDoc {
    let mut plan = crate::plan::PlanDoc::default();
    plan.edit().set_title(title);
    plan.edit().set_section("Approach", "Do the work.");
    plan.edit().add_task("Ship it");
    plan
}

pub(super) fn sample_verification_run(
    started_at_ms: i64,
    command: &str,
) -> crate::verification::VerificationRunRecord {
    crate::verification::VerificationRunRecord {
        kind: crate::verification::VerificationKind::Test,
        status: crate::verification::VerificationRunStatus::Passed,
        checks: vec![crate::verification::VerificationCheckRecord {
            name: "Rust tests".to_string(),
            command: command.to_string(),
            status: crate::verification::VerificationCheckStatus::Passed,
            tool_call_id: Some(format!("call-{started_at_ms}")),
            exit_code: Some(0),
            completed_at_ms: Some(started_at_ms + 10),
            attempt_count: 1,
            last_failure_signature: None,
            binding: None,
            delivered_binding: None,
            attempt_timestamps_ms: vec![started_at_ms + 10],
            failure_signatures: Vec::new(),
            terminal_reason_kind: None,
            shared_job_key: None,
        }],
        started_at_ms,
        finished_at_ms: Some(started_at_ms + 20),
        observed_final_workspace: Some(true),
        workspace_changes_after_last_check: Vec::new(),
        repair_attempts: 0,
        reasoning_escalations: Vec::new(),
        terminal_reason: None,
        terminal_reason_kind: None,
        unasked: false,
        delivered_workspace_binding: None,
        shared_job_key: None,
    }
}

pub(super) fn sample_self_review_run(
    started_at_ms: i64,
    diff_line_count: u32,
) -> crate::self_review::SelfReviewRunRecord {
    crate::self_review::SelfReviewRunRecord {
        tool_call_id: Some(format!("self-review-{started_at_ms}")),
        started_at_ms,
        mode: crate::self_review::SelfReviewMode::Auto,
        scope: crate::self_review::SelfReviewScope::Scoped,
        diff_line_count,
        reviewer_duration_ms: 25,
        reviewer_prompt_tokens: 100,
        reviewer_completion_tokens: 20,
        reviewer_cost_micros: Some(5),
        status: crate::self_review::SelfReviewRunStatus::Succeeded,
        result: Some("No findings.".to_string()),
        findings: crate::self_review::SelfReviewFindingCounts::default(),
        disposition: Some(crate::self_review::SelfReviewDisposition::NoneNeeded),
    }
}

pub(super) fn section_only_plan(title: &str) -> crate::plan::PlanDoc {
    let mut plan = crate::plan::PlanDoc::default();
    plan.edit().set_title(title);
    plan.edit()
        .set_section("Approach", "Do the work without checklist tasks.");
    plan
}

pub(super) fn authorized_codex_store() -> SessionStore {
    let mut store = SessionStore::default();
    store.ensure_provider("opencode");
    store.ensure_provider("codex");
    store.session_mut("codex").api_key = "codex-token".to_string();
    store.session_mut("codex").account_id = "codex-account".to_string();
    store
}

pub(super) fn test_model_catalog() -> Arc<crate::model_catalog::ModelCatalog> {
    let catalog = crate::model_catalog::ModelCatalog::load_builtin().unwrap();
    let codex = "codex"
        .parse::<crate::model_catalog::ConnectionId>()
        .unwrap();
    catalog
        .write_live_availability(
            &codex,
            crate::model_catalog::LiveModelAvailability::from_remote_ids(["gpt-5.5".to_string()]),
        )
        .unwrap();
    Arc::new(catalog)
}

pub(super) fn zero_signatures() -> PersistedSnapshotSignatures {
    PersistedSnapshotSignatures::default()
}

pub(super) fn empty_repo_map_injector() -> RepoMapInjector {
    let (_sender, receiver) = tokio::sync::watch::channel(Some(String::new()));
    RepoMapInjector::new(receiver)
}

pub(super) async fn storage_with_active_session(
    project_root: &std::path::Path,
) -> (Storage, SessionId) {
    let storage = Storage::open_at(project_root.join("bonsai.db"))
        .await
        .unwrap();
    let session_id = storage
        .start_session(
            project_root,
            "codex",
            "test-model",
            crate::provider::ReasoningSelection::default(),
        )
        .await
        .unwrap();
    (storage, session_id)
}

pub(super) fn persistence_deps<'a>(
    storage: &'a Storage,
    project_root: &'a std::path::Path,
    current_session_id: SessionId,
) -> PersistenceCommandDeps<'a> {
    PersistenceCommandDeps {
        storage,
        agent: test_agent(Box::new(CompleteProvider)),
        memory: None,
        session_store: Arc::new(Mutex::new(SessionStore::default())),
        registry: Arc::new(ProviderRegistry::default_registry()),
        model_catalog: test_model_catalog(),
        todo_store: Arc::new(Mutex::new(crate::todo::TodoStore::new())),
        plan_store: Arc::new(Mutex::new(crate::plan::PlanDoc::default())),
        project_root,
        active_session_id: Arc::new(Mutex::new(Some(current_session_id))),
    }
}

pub(super) fn runtime_action_deps(
    storage: &Storage,
    project_root: &std::path::Path,
    current_session_id: SessionId,
    session_store: Arc<Mutex<SessionStore>>,
    runtime_sender: mpsc::UnboundedSender<RuntimeEvent>,
) -> Arc<RuntimeActionDeps> {
    let (interaction, _interaction_rx) = InteractionService::new();
    Arc::new(RuntimeActionDeps {
        interaction: Arc::new(interaction),
        runtime_sender,
        agent: test_agent(Box::new(CompleteProvider)),
        memory: None,
        yolo_mode: crate::yolo::YoloMode::new(),
        session_store,
        permissions: crate::permissions::PermissionManager::memory_only(),
        domain_permissions: crate::permissions::PermissionManager::memory_only_domains(),
        registry: Arc::new(ProviderRegistry::default_registry()),
        model_catalog: test_model_catalog(),
        storage: storage.clone(),
        project_root: project_root.to_path_buf(),
        session_project_root: (project_root).to_path_buf(),
        active_session_id: Arc::new(Mutex::new(Some(current_session_id))),
        todo_store: Arc::new(Mutex::new(crate::todo::TodoStore::new())),
        plan_store: Arc::new(Mutex::new(crate::plan::PlanDoc::default())),
        sink: Arc::new(NullSink),
        background_tasks: Arc::new(BackgroundTaskRegistry::new()),
        terminals: Arc::new(crate::terminal::TerminalRegistry::new()),
        peer_bus: None,
    })
}

pub(super) fn context_report() -> crate::agent::ContextReport {
    crate::agent::ContextReport {
        budget_tokens: 120_000,
        entries: vec![crate::agent::ContextEntry {
            role: crate::agent::ContextRole::User,
            tokens: 12,
            text: "active context".to_string(),
        }],
        last_prompt_tokens: Some(12),
        last_completion_tokens: Some(3),
        session_prompt_tokens: 12,
        session_completion_tokens: 3,
        ..Default::default()
    }
}

pub(super) fn session_summary(id: i64) -> crate::storage::SessionSummary {
    crate::storage::SessionSummary {
        id: crate::storage::SessionId::from_raw(id),
        project_path: "/Users/wojtek/code/bonsai".to_string(),
        name: format!("Session {id}"),
        summary: "Work in progress".to_string(),
        provider_id: "minimax-coding-plan".to_string(),
        model: "MiniMax-M3".to_string(),
        reasoning: ReasoningSelection::default(),
        status: crate::storage::SessionStatus::Active,
        kind: crate::storage::SessionKind::Task,
        lifecycle_diagnostic: None,
        terminal_reason: None,
        archived_at_ms: None,
        latest_task: None,
        updated_at_ms: 1_000,
        message_count: 0,
        prompt_token_count: 0,
        completion_token_count: 0,
        cache_read_input_token_count: 0,
        cache_creation_input_token_count: 0,
        cache_measured_input_token_count: 0,
        cost_micros: 0,
        no_cache_cost_micros: 0,
        source_plan_id: None,
        forked_from: None,
    }
}

pub(super) async fn running_tasks() -> (TaskController, mpsc::UnboundedReceiver<RuntimeEvent>) {
    let (runtime_tx, runtime_rx) = mpsc::unbounded_channel();
    let mut tasks = TaskController::new(runtime_tx);
    tasks
        .start_agent_run(
            test_agent(Box::new(BlockingProvider)),
            crate::agent::UserInput::from_text("initial"),
            Arc::new(NullSink),
            crate::agent::ActivePersona::Builtin(AgentMode::Coding),
        )
        .expect("agent run should start");
    tokio::task::yield_now().await;
    (tasks, runtime_rx)
}

/// A minimal tool whose only job is to occupy a registry slot so
/// `to_openai_tools` produces a schema and the context report's tool-schema
/// count reflects the registry size. Mirrors `MockTool` in `agent.rs`.
pub(super) struct StubTool {
    pub(super) name: &'static str,
}

impl StubTool {
    pub(super) fn new(name: &'static str) -> Self {
        Self { name }
    }
}

#[async_trait]
impl Tool for StubTool {
    fn name(&self) -> &str {
        self.name
    }

    fn description(&self) -> &str {
        "stub tool"
    }

    fn parameters_schema(&self) -> serde_json::Value {
        serde_json::json!({"type": "object", "properties": {}})
    }

    async fn execute(&self, _args: serde_json::Value) -> anyhow::Result<ToolOutput> {
        Ok(ToolOutput::Text("ok".to_string()))
    }
}

pub(super) fn stub_registry(names: &[&'static str]) -> Arc<ToolRegistry> {
    let mut registry = ToolRegistry::new();
    for name in names {
        registry.register(Arc::new(StubTool::new(name)));
    }
    Arc::new(registry)
}

/// Build an agent whose coding/planning registries differ in size so a
/// view change produces a visibly different tool-schema count.
pub(super) fn agent_with_distinct_registries() -> Arc<Mutex<Agent>> {
    let fixture = TestFixture::new();
    Arc::new(Mutex::new(
        Agent::new(
            Box::new(CompleteProvider),
            stub_registry(&["read"]),
            stub_registry(&["read", "glob"]),
            fixture.read_tracker.clone(),
            String::new(),
            fixture.project_root.clone(),
        )
        .expect("test agent should build"),
    ))
}

pub(super) fn review_finding(issue: &str) -> crate::plan::Finding {
    crate::plan::Finding {
        severity: crate::plan::Severity::Major,
        file: Some("src/foo.rs".to_string()),
        line: Some(42),
        issue: issue.to_string(),
        required_fix: "fix it".to_string(),
        acceptance_tests: vec!["test passes".to_string()],
        source_ids: vec!["call-1".to_string()],
        task: None,
        resolved: false,
    }
}
