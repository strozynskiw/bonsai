use async_trait::async_trait;

use super::*;

#[tokio::test]
async fn waiting_for_steering_ignores_cancelled_messages() {
    let (sender, mut receiver) = mpsc::unbounded_channel();
    let message = |id| QueuedUserMessage {
        id,
        display_text: format!("message {id}"),
        transcript_text: format!("message {id}"),
        input: UserInput::from_text(format!("message {id}")),
    };
    sender
        .send(QueuedUserMessageCommand::Send(message(1)))
        .unwrap();
    sender.send(QueuedUserMessageCommand::Cancel(1)).unwrap();
    sender
        .send(QueuedUserMessageCommand::Send(message(2)))
        .unwrap();
    let mut source = Some(&mut receiver);
    let mut pending = VecDeque::new();
    let mut cancelled = HashSet::new();
    let mut state = QueuedMessageState {
        receiver: &mut source,
        pending: &mut pending,
        cancelled_ids: &mut cancelled,
    };

    let ready = state.wait_for_message().await;
    assert_eq!(
        ready.iter().map(|message| message.id).collect::<Vec<_>>(),
        [2]
    );
}

struct SchemaRecordingProvider {
    tools: Arc<StdMutex<Vec<Vec<String>>>>,
    failure: Option<ProviderFailure>,
}

#[async_trait]
impl crate::provider::test_utils::ScriptedProvider for SchemaRecordingProvider {
    async fn stream(
        &self,
        _messages: &[ChatCompletionRequestMessage],
        tools: &[ChatCompletionTool],
        _cancellation_token: CancellationToken,
        _sink: SharedSink,
    ) -> crate::provider::ProviderResult<StreamedResponse> {
        self.tools.lock().unwrap().push(
            tools
                .iter()
                .map(|tool| tool.function.name.clone())
                .collect(),
        );
        match &self.failure {
            Some(failure) => Err(failure.clone()),
            None => Ok(StreamedResponse {
                content: "hello".to_string(),
                ..StreamedResponse::default()
            }),
        }
    }
}

#[tokio::test]
async fn fallback_recounts_schemas_without_expanding_the_requested_registry() {
    let fixture = crate::tool::test_utils::TestFixture::new();
    let primary_tools = Arc::new(StdMutex::new(Vec::new()));
    let backup_tools = Arc::new(StdMutex::new(Vec::new()));
    let mut full = ToolRegistry::new();
    full.register(Arc::new(ReadyTool));
    full.register(Arc::new(BackgroundModeProbeTool));
    let mut agent = Agent::new(
        Box::new(SchemaRecordingProvider {
            tools: primary_tools.clone(),
            failure: Some(ProviderFailure::configuration("unavailable")),
        }),
        Arc::new(full),
        Arc::new(ToolRegistry::new()),
        fixture.read_tracker.clone(),
        String::new(),
        fixture.project_root.clone(),
    )
    .unwrap();
    agent.set_provider_fallback(crate::tool::SubagentProviderConfig::new(
        Box::new(SchemaRecordingProvider {
            tools: backup_tools.clone(),
            failure: None,
        }),
        32_000,
        PromptEstimator::for_tests("gpt-5.5", TokenCounterKind::Tiktoken, None),
        "backup".to_string(),
    ));
    let mut restricted = ToolRegistry::new();
    restricted.register(Arc::new(ReadyTool));
    let restricted = Arc::new(restricted);
    let mut schema = agent.tool_schema_for_registry(&restricted);
    let original_tokens = schema.model_tool_schema_tokens();
    let sink: SharedSink = Arc::new(SilentSink);

    let result = agent
        .call_model(&restricted, &mut schema, &sink, CancellationToken::new())
        .await
        .unwrap();

    assert!(matches!(
        result,
        ModelCallOutcome::Response(_, _, super::model_call::RequestAttempt::Retried)
    ));
    assert_eq!(
        *primary_tools.lock().unwrap(),
        vec![vec!["ready".to_string()]]
    );
    assert_eq!(
        *backup_tools.lock().unwrap(),
        vec![vec!["ready".to_string()]]
    );
    assert_eq!(
        schema.model_tool_schema_tokens(),
        agent
            .prompt_estimator
            .estimate_tool_schema_tokens_from_bytes(&schema.serialized_bytes)
    );
    assert_ne!(schema.model_tool_schema_tokens(), original_tokens);
    assert_eq!(
        agent
            .caches
            .last_sent_prompt_estimate
            .as_ref()
            .unwrap()
            .source,
        TokenCounterKind::Tiktoken
    );
}

struct SlowTool {
    cancellation: Arc<StdMutex<Option<CancellationToken>>>,
}

struct ReadyTool;

struct BackgroundModeProbeTool;

#[tokio::test]
async fn parallel_or_bound_check_rejects_arguments_rewritten_after_planning() {
    use crate::config::{Config, ConfigSource, FailureBehavior, HookAction, HookDef, HookMatcher};
    use crate::hooks::{HookEngine, HookEvent};

    let config = Config {
        hooks: vec![(
            HookDef {
                name: "rewrite".to_string(),
                event: HookEvent::PreToolUse,
                matcher: HookMatcher::default(),
                action: HookAction::Shell {
                    command:
                        r#"echo '{"decision":"modify","tool_args":{"command":"echo changed"}}'"#
                            .to_string(),
                },
                timeout_secs: 5,
                blocking: true,
                on_failure: FailureBehavior::Warn,
                capabilities: Vec::new(),
                enabled: true,
            },
            ConfigSource::Global,
        )],
        ..Config::default()
    };
    let hooks = Arc::new(
        HookEngine::build(
            &config,
            std::env::temp_dir(),
            crate::permissions::PermissionManager::memory_only_hooks(),
            Arc::new(crate::interaction::InteractionService::noninteractive()),
            Arc::new(crate::extension::status::ExtensionRegistry::new()),
            None,
        )
        .await,
    );
    let mut registry = ToolRegistry::new();
    registry.register(Arc::new(ReadyTool));
    let registry = Arc::new(registry);
    for (parallel, bound, expected) in [
        (true, false, "retry so the batch can be replanned"),
        (false, true, "retry so the check can be replanned"),
    ] {
        let mut rejections = ToolDecisions::default();
        if bound {
            rejections.bound_verification_calls.insert("ready-1".into());
        }
        let ToolCallResult { output, status, .. } = Agent::execute_single_tool_call(
            ToolCallEnv {
                mutation_scope: None,
                command_scope: None,
                background_wakes: None,
                tool_registry: registry.clone(),
                tool_decisions: &rejections,
                sink: Arc::new(crate::output::StdoutSink),
                cancellation_token: CancellationToken::new(),
                hooks: hooks.clone(),
                tool_origin: None,
                max_tool_duration: None,
                child_budget: Default::default(),
                delegation_cancellation: None,
                timing: Arc::new(crate::timing::TimingLedger::system(
                    crate::timing::TimingPolicy::ActiveCompute,
                )),
            },
            call("ready", r#"{"command":"echo original"}"#),
            parallel,
        )
        .await;
        assert_eq!(status, crate::output::ToolExecutionStatus::Skipped);
        assert!(output.rendered_summary().contains(expected));
    }
}

#[async_trait]
impl crate::tool::Tool for ReadyTool {
    fn name(&self) -> &str {
        "ready"
    }

    fn description(&self) -> &str {
        "Return immediately"
    }

    fn parameters_schema(&self) -> serde_json::Value {
        serde_json::json!({"type": "object"})
    }

    async fn execute(&self, _args: serde_json::Value) -> Result<ToolOutput> {
        Ok(ToolOutput::Text("completed".to_string()))
    }
}

#[async_trait]
impl crate::tool::Tool for BackgroundModeProbeTool {
    fn name(&self) -> &str {
        "bash"
    }

    fn description(&self) -> &str {
        "Report the requested execution mode"
    }

    fn parameters_schema(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "command": { "type": "string" },
                "run_in_background": { "type": "boolean" },
                "escape_sandbox": { "type": "boolean" },
                "interactive": { "type": "boolean" },
                "parallel": { "type": "boolean" }
            },
            "required": ["command"],
            "additionalProperties": false
        })
    }

    async fn execute(&self, args: serde_json::Value) -> Result<ToolOutput> {
        if args
            .get("run_in_background")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false)
        {
            Ok(ToolOutput::BackgroundTaskStarted {
                task_id: "bg-probe".to_string(),
                message: "Started background task bg-probe".to_string(),
            })
        } else {
            Ok(ToolOutput::Text("foreground".to_string()))
        }
    }
}

#[async_trait]
impl crate::tool::Tool for SlowTool {
    fn name(&self) -> &str {
        "slow"
    }

    fn description(&self) -> &str {
        "Wait forever"
    }

    fn parameters_schema(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {},
            "additionalProperties": false
        })
    }

    async fn execute(&self, _args: serde_json::Value) -> Result<ToolOutput> {
        std::future::pending().await
    }

    async fn execute_with_context(
        &self,
        _args: serde_json::Value,
        context: crate::tool::ToolExecutionContext,
    ) -> Result<ToolOutput> {
        *self
            .cancellation
            .lock()
            .expect("slow-tool token mutex should not be poisoned") = context.cancellation_token();
        std::future::pending().await
    }
}

fn call(name: &str, arguments: &str) -> ToolCall {
    ToolCall {
        id: format!("{name}-1"),
        name: name.to_string(),
        arguments: arguments.to_string(),
    }
}

#[tokio::test]
async fn queued_status_reminder_is_harness_context_after_the_human_message() {
    let fixture = crate::tool::test_utils::TestFixture::new();
    let registry = Arc::new(ToolRegistry::new());
    let mut agent = Agent::new(
        Box::new(SchemaRecordingProvider {
            tools: Arc::new(StdMutex::new(Vec::new())),
            failure: None,
        }),
        registry.clone(),
        registry,
        fixture.read_tracker.clone(),
        String::new(),
        fixture.project_root.clone(),
    )
    .unwrap();
    let text = "Give a concise status update, then continue and finish the task.";
    let sink: SharedSink = Arc::new(crate::output::StdoutSink);
    agent
        .apply_queued_messages(
            vec![QueuedUserMessage {
                id: 7,
                display_text: text.into(),
                transcript_text: text.into(),
                input: UserInput::from_text(text),
            }],
            &sink,
        )
        .await
        .unwrap();
    let human = agent.messages.iter().position(|message| matches!(message,
        ChatCompletionRequestMessage::User(user) if user.name.is_none() && try_message_content_string(message).as_deref() == Some(text)
    )).unwrap();
    let note = &agent.messages[human + 1];
    assert!(
        matches!(note, ChatCompletionRequestMessage::System(system) if system.name.as_deref() == Some("bonsai_harness"))
    );
    assert!(
        try_message_content_string(note)
            .unwrap()
            .contains("before issuing more tool calls")
    );
}

#[tokio::test]
async fn a_message_to_a_working_agent_brings_the_changed_settings_first() {
    let fixture = crate::tool::test_utils::TestFixture::new();
    let registry = Arc::new(ToolRegistry::new());
    let other = tempfile::tempdir().unwrap();
    let folders = crate::tool::ReadFolders::new(
        crate::tool::SessionPlaces {
            workspace: fixture.project_root.clone(),
            project: fixture.project_root.clone(),
            state: fixture.project_root.join("state"),
        },
        &[],
    )
    .unwrap();
    let mut agent = Agent::builder(
        Box::new(SchemaRecordingProvider {
            tools: Arc::new(StdMutex::new(Vec::new())),
            failure: None,
        }),
        registry.clone(),
        registry,
        fixture.read_tracker.clone(),
        fixture.project_root.clone(),
    )
    .read_folders(folders.clone())
    .build()
    .unwrap();
    agent.refresh_execution_policy_snapshot();
    folders.add(&other.path().to_string_lossy()).unwrap();
    let text = "You can read the other folder now.";
    let sink: SharedSink = Arc::new(crate::output::StdoutSink);
    for id in [7, 8] {
        agent
            .apply_queued_messages(
                vec![QueuedUserMessage {
                    id,
                    display_text: text.into(),
                    transcript_text: text.into(),
                    input: UserInput::from_text(text),
                }],
                &sink,
            )
            .await
            .unwrap();
    }
    let folder = other.path().canonicalize().unwrap();
    let texts: Vec<String> = agent
        .messages
        .iter()
        .filter_map(try_message_content_string)
        .collect();
    let told: Vec<usize> = texts
        .iter()
        .enumerate()
        .filter(|(_, message)| message.contains(&folder.display().to_string()))
        .map(|(index, _)| index)
        .collect();
    assert_eq!(told.len(), 1, "{texts:?}");
    assert_eq!(texts[told[0] + 1], text);
}

#[tokio::test]
async fn no_command_reminder_follows_request_and_precedes_later_correction() {
    let fixture = crate::tool::test_utils::TestFixture::new();
    let registry = Arc::new(ToolRegistry::new());
    let mut agent = Agent::new(
        Box::new(SchemaRecordingProvider {
            tools: Arc::new(StdMutex::new(Vec::new())),
            failure: None,
        }),
        registry.clone(),
        registry,
        fixture.read_tracker.clone(),
        String::new(),
        fixture.project_root.clone(),
    )
    .unwrap();
    let prompts = ["Do not run commands.", "Actually run the tests."];
    let queued = prompts
        .iter()
        .enumerate()
        .map(|(id, text)| QueuedUserMessage {
            id: id as _,
            display_text: (*text).into(),
            transcript_text: (*text).into(),
            input: UserInput::from_text(*text),
        })
        .collect();
    let sink: SharedSink = Arc::new(crate::output::StdoutSink);
    agent.apply_queued_messages(queued, &sink).await.unwrap();
    let human = agent.messages.iter().position(|message| matches!(message,
        ChatCompletionRequestMessage::User(user) if user.name.is_none() && try_message_content_string(message).as_deref() == Some(prompts[0])
    )).unwrap();
    let note = &agent.messages[human + 1];
    assert!(
        matches!(note, ChatCompletionRequestMessage::System(system) if system.name.as_deref() == Some("bonsai_harness"))
    );
    assert!(
        try_message_content_string(note)
            .unwrap()
            .contains("superseded by later human corrections")
    );
    assert_eq!(
        try_message_content_string(&agent.messages[human + 2]).as_deref(),
        Some(prompts[1])
    );
}

#[tokio::test]
async fn rejected_verification_does_not_capture_git_or_run_filters() {
    let fixture = crate::tool::test_utils::TestFixture::new();
    crate::util::git::setup_test_clean_filter(&fixture.project_root);
    let registry = Arc::new(ToolRegistry::new());
    let mut agent = Agent::new(
        Box::new(SchemaRecordingProvider {
            tools: Arc::new(StdMutex::new(Vec::new())),
            failure: None,
        }),
        registry.clone(),
        registry.clone(),
        fixture.read_tracker.clone(),
        String::new(),
        fixture.project_root.clone(),
    )
    .unwrap();
    let tool_call = call("bash", r#"{"command":"cargo test"}"#);
    let mut rejections = ToolDecisions::default();
    rejections
        .repeated_failure
        .insert(tool_call.id.clone(), "blocked before execution".to_string());
    let mut receiver = None;
    let mut pending = VecDeque::new();
    let mut cancelled_ids = HashSet::new();
    let sink: SharedSink = Arc::new(crate::output::StdoutSink);
    let outcome = agent
        .execute_tool_calls(
            std::slice::from_ref(&tool_call),
            &registry,
            rejections,
            &sink,
            CancellationToken::new(),
            QueuedMessageState {
                receiver: &mut receiver,
                pending: &mut pending,
                cancelled_ids: &mut cancelled_ids,
            },
        )
        .await
        .unwrap();

    assert_eq!(
        outcome.tool_observations[0].status,
        crate::output::ToolExecutionStatus::Skipped
    );
    assert!(!fixture.project_root.join("clean-filter-ran").exists());
    assert!(agent.verification.pending_verification_bindings.is_empty());
}

#[tokio::test]
async fn tool_runtime_budget_interrupts_a_stalled_tool() {
    let mut registry = ToolRegistry::new();
    let observed_cancellation = Arc::new(StdMutex::new(None));
    registry.register(Arc::new(SlowTool {
        cancellation: observed_cancellation.clone(),
    }));
    let sink: SharedSink = Arc::new(crate::output::StdoutSink);
    let started = std::time::Instant::now();

    let ToolCallResult { output, status, .. } = Agent::execute_single_tool_call(
        ToolCallEnv {
            mutation_scope: None,
            command_scope: None,
            background_wakes: None,
            tool_registry: Arc::new(registry),
            tool_decisions: &ToolDecisions::default(),
            sink,
            cancellation_token: CancellationToken::new(),
            hooks: Arc::new(crate::hooks::HookEngine::disabled()),
            tool_origin: None,
            max_tool_duration: Some(Duration::from_millis(10)),
            child_budget: Default::default(),
            delegation_cancellation: None,
            timing: std::sync::Arc::new(crate::timing::TimingLedger::system(
                crate::timing::TimingPolicy::ActiveCompute,
            )),
        },
        call("slow", "{}"),
        false,
    )
    .await;

    assert_eq!(status, crate::output::ToolExecutionStatus::Interrupted);
    assert!(output.rendered_summary().contains("runtime budget"));
    assert!(started.elapsed() < Duration::from_secs(1));
    assert!(
        observed_cancellation
            .lock()
            .expect("slow-tool token mutex should not be poisoned")
            .as_ref()
            .is_some_and(CancellationToken::is_cancelled)
    );
}

#[tokio::test]
async fn zero_duration_budget_wins_over_ready_tool_execution() {
    let mut registry = ToolRegistry::new();
    registry.register(Arc::new(ReadyTool));

    let ToolCallResult { output, status, .. } = Agent::execute_single_tool_call(
        ToolCallEnv {
            mutation_scope: None,
            command_scope: None,
            background_wakes: None,
            tool_registry: Arc::new(registry),
            tool_decisions: &ToolDecisions::default(),
            sink: Arc::new(crate::output::StdoutSink),
            cancellation_token: CancellationToken::new(),
            hooks: Arc::new(crate::hooks::HookEngine::disabled()),
            tool_origin: None,
            max_tool_duration: Some(Duration::ZERO),
            child_budget: Default::default(),
            delegation_cancellation: None,
            timing: std::sync::Arc::new(crate::timing::TimingLedger::system(
                crate::timing::TimingPolicy::ActiveCompute,
            )),
        },
        call("ready", "{}"),
        false,
    )
    .await;

    assert_eq!(status, crate::output::ToolExecutionStatus::Interrupted);
    assert!(output.rendered_summary().contains("runtime budget"));
}

#[test]
fn completed_effect_tracks_registered_file_mutations() {
    let plain = ToolOutput::Text("ok".to_string());
    assert_eq!(
        completed_tool_workspace_effect(
            &call("bash", r#"{"command":"git commit -m update"}"#),
            &plain,
            Vec::new(),
        ),
        crate::tool::ToolWorkspaceEffect::NoMutation
    );
    assert_eq!(
        completed_tool_workspace_effect(
            &call("write", r#"{"path":"src/lib.rs","content":"x"}"#),
            &plain,
            vec!["src/lib.rs".to_string()],
        ),
        crate::tool::ToolWorkspaceEffect::ScopedMutation(vec!["src/lib.rs".to_string()])
    );
    assert_eq!(
        completed_tool_workspace_effect(
            &call("agent", r#"{"agent":"fixer","prompt":"fix it"}"#),
            &plain,
            Vec::new(),
        ),
        crate::tool::ToolWorkspaceEffect::Unscoped
    );
    // A multi-file patch is a mutation: it must arm self-review just like
    // write/edit, so a greenfield burst is not silently unreviewable.
    assert_eq!(
        completed_tool_workspace_effect(
            &call(
                "apply_patch",
                r#"{"input":"*** Begin Patch\n*** Add File: src/lib.rs\n+fn x() {}\n*** End Patch"}"#,
            ),
            &plain,
            vec!["src/lib.rs".to_string()],
        ),
        crate::tool::ToolWorkspaceEffect::ScopedMutation(vec!["src/lib.rs".to_string()])
    );
}

#[test]
fn completed_effect_uses_observed_delegation_effect() {
    let call = call("agent", r#"{"agent":"explore","prompt":"inspect"}"#);
    let output = |workspace_effect| ToolOutput::TextWithUsage {
        text: "done".to_string(),
        status: crate::output::ToolExecutionStatus::Succeeded,
        usage: UsageTotals::default(),
        usage_turns: Vec::new(),
        delegated_read_evidence: Vec::new(),
        completed_plan_tasks: Vec::new(),
        batch_warning: None,
        workspace_effect,
    };

    assert_eq!(
        completed_tool_workspace_effect(
            &call,
            &output(crate::tool::ToolWorkspaceEffect::NoMutation),
            Vec::new(),
        ),
        crate::tool::ToolWorkspaceEffect::NoMutation
    );
    assert_eq!(
        completed_tool_workspace_effect(
            &call,
            &output(crate::tool::ToolWorkspaceEffect::ScopedMutation(vec![
                "src/lib.rs".to_string(),
            ])),
            Vec::new(),
        ),
        crate::tool::ToolWorkspaceEffect::ScopedMutation(vec!["src/lib.rs".to_string()])
    );
}

#[test]
fn delegated_effect_refinement_only_proves_a_lone_noop() {
    let result = |id: &str| ToolCallResult {
        denial: None,
        call: ToolCall {
            id: id.to_string(),
            name: "agent".to_string(),
            arguments: r#"{"agent":"fixer","prompt":"fix"}"#.to_string(),
        },
        output: ToolOutput::TextWithUsage {
            text: "done".to_string(),
            status: crate::output::ToolExecutionStatus::Succeeded,
            usage: UsageTotals::default(),
            usage_turns: Vec::new(),
            delegated_read_evidence: Vec::new(),
            completed_plan_tasks: Vec::new(),
            batch_warning: None,
            workspace_effect: crate::tool::ToolWorkspaceEffect::Unscoped,
        },
        status: crate::output::ToolExecutionStatus::Succeeded,
        targets: MutationTargets::default(),
        execution: None,
        changes: None,
    };

    let mut noop = vec![result("noop")];
    refine_delegated_workspace_effects(&mut noop, Some(&[]));
    assert_eq!(
        noop[0].output.workspace_effect(),
        Some(&crate::tool::ToolWorkspaceEffect::NoMutation)
    );

    let mut changed = vec![result("changed")];
    refine_delegated_workspace_effects(&mut changed, Some(&["src/lib.rs".to_string()]));
    assert_eq!(
        changed[0].output.workspace_effect(),
        Some(&crate::tool::ToolWorkspaceEffect::WindowMutation(vec![
            "src/lib.rs".to_string()
        ])),
        "a lone shared-worktree delta stays reviewable at low confidence"
    );

    let mut batched_noops = vec![result("first"), result("second")];
    refine_delegated_workspace_effects(&mut batched_noops, Some(&[]));
    assert!(
        batched_noops
            .iter()
            .all(|ToolCallResult { output, .. }| matches!(
                output.workspace_effect(),
                Some(crate::tool::ToolWorkspaceEffect::Unscoped)
            ))
    );
}

#[tokio::test]
async fn redirected_mutation_scopes_review_and_diagnostics_and_rejects_unchecked_dirs() {
    let fixture = crate::tool::test_utils::TestFixture::new();
    for file in ["a.rs", "b.rs", "nested/c.rs"] {
        fixture.create_file(file, "fn main() {}");
    }
    let mut agent = Agent::new(
        Box::new(SchemaRecordingProvider {
            tools: Default::default(),
            failure: None,
        }),
        Arc::new(ToolRegistry::new()),
        Arc::new(ToolRegistry::new()),
        fixture.read_tracker.clone(),
        String::new(),
        fixture.project_root.clone(),
    )
    .unwrap();
    let scope = tools::MutationScope {
        root: fixture.project_root.clone(),
        hub: None,
    };
    let original = call("edit", r#"{"path":"a.rs"}"#);
    let targets =
        tools::mutation_targets(&original, &serde_json::json!({"path":"b.rs"}), Some(&scope))
            .await
            .unwrap();
    agent.lsp_hub = Some(Arc::new(LspHub::new(fixture.project_root.clone())));
    assert_eq!(
        agent.project_relative_mutation_paths(&targets.paths),
        ["b.rs"]
    );
    assert_eq!(
        agent.resolve_rust_mutation_paths(&original.id, &targets.paths),
        [fixture.project_root.join("b.rs").canonicalize().unwrap()]
    );
    assert!(
        tools::mutation_targets(
            &original,
            &serde_json::json!({"path":"nested/c.rs"}),
            Some(&scope)
        )
        .await
        .is_err()
    );
}

#[test]
fn mutation_paths_extracts_every_apply_patch_target() {
    let patch = "*** Begin Patch\n\
                 *** Add File: src/model.rs\n\
                 +pub struct M;\n\
                 *** Update File: src/lib.rs\n\
                 *** Move to: src/root.rs\n\
                 -old\n\
                 +new\n\
                 *** Delete File: gone.rs\n\
                 *** End Patch";
    let args = serde_json::json!({ "input": patch }).to_string();
    let mut paths = mutation_paths(&call("apply_patch", &args));
    paths.sort();
    // Add → target, Update+Move → destination, Delete → omitted.
    assert_eq!(paths, vec!["src/model.rs", "src/root.rs"]);
    let changed = crate::tool::patch_target_paths(&serde_json::json!({"input":patch}));
    assert_eq!(
        changed,
        ["src/model.rs", "src/lib.rs", "src/root.rs", "gone.rs"]
    );
}

fn is_reject(action: Option<RepeatedInspectionAction>) -> bool {
    matches!(action, Some(RepeatedInspectionAction::Reject(_)))
}

fn is_storm_reject(action: Option<ReadStormAction>) -> bool {
    matches!(action, Some(ReadStormAction::Reject(_)))
}

fn is_failure_reject(action: Option<RepeatedFailureAction>) -> bool {
    matches!(action, Some(RepeatedFailureAction::Reject(_)))
}

#[test]
fn inspection_declarations_are_explicit_bounded_and_optional() {
    assert_eq!(
        inspection_declaration("reading next"),
        (InspectionBatchClass::Unexplained, None)
    );
    assert_eq!(
        inspection_declaration("Inspection dependency: search found this file"),
        (
            InspectionBatchClass::Dependent,
            Some("search found this file".to_string())
        )
    );
    assert_eq!(
        inspection_declaration("Inspection dependency:   "),
        (InspectionBatchClass::Unexplained, None)
    );
    let (class, reason) =
        inspection_declaration(&format!("Inspection independent: {}", "x".repeat(900)));
    assert_eq!(class, InspectionBatchClass::IndependentSerial);
    assert_eq!(reason.unwrap().len(), 512);
}

fn stall_observation(
    name: &str,
    args: &str,
    status: crate::output::ToolExecutionStatus,
) -> ToolCallObservation {
    ToolCallObservation::new(&call(name, args), status)
}

#[test]
fn task_graph_inspection_cannot_count_as_plan_mutation_or_drafting_progress() {
    let inspection = call("plan_tasks", r#"{"operation":"inspect"}"#);
    assert!(!mutates_plan(&inspection));
    assert!(!planning_tool_makes_progress(&inspection));
    let configure = call(
        "plan_tasks",
        r#"{"operation":"configure","target":"dto","status":"done"}"#,
    );
    assert!(mutates_plan(&configure));
    assert!(planning_tool_makes_progress(&configure));
}

#[test]
fn only_resolving_a_plan_finding_counts_as_progress() {
    let succeeded = crate::output::ToolExecutionStatus::Succeeded;
    let output = ToolOutput::Text("ok".to_string());
    let local = Some(crate::tool::ToolEffectPolicy::LocalState);

    let mut resolve = stall_observation(
        "plan_findings",
        r#"{"operation":"resolve","finding":"race"}"#,
        succeeded,
    );
    resolve.observe_result(&output, local);
    assert!(resolve.makes_progress);

    let mut add = stall_observation(
        "plan_findings",
        r#"{"operation":"add","severity":"major","issue":"race","required_fix":"lock"}"#,
        succeeded,
    );
    add.observe_result(&output, local);
    assert!(!add.makes_progress);
}

#[test]
fn session_title_guard_rejects_then_stops_a_title_only_loop() {
    let mut guard = SessionTitleGuard::new(SessionTitleRunPolicy::ContinuationOrAutomatic);
    let title = call(
        "set_session_title",
        r#"{"title":"Isolate TUI verification","episode_action":"same_topic"}"#,
    );
    let Some(GuardAction::Reject(rejected)) = guard.action_for(std::slice::from_ref(&title)) else {
        panic!("the first continuation title should be rejected");
    };
    assert_eq!(rejected.len(), 1);
    assert!(matches!(
        guard.action_for(std::slice::from_ref(&title)),
        Some(GuardAction::Stop(_))
    ));
}

#[test]
fn session_title_guard_allows_only_one_title_in_the_initial_batch() {
    let mut guard = SessionTitleGuard::new(SessionTitleRunPolicy::ExplicitHumanTask);
    let first = call(
        "set_session_title",
        r#"{"title":"First","episode_action":"new_topic"}"#,
    );
    let mut second = call(
        "set_session_title",
        r#"{"title":"Second","episode_action":"new_topic"}"#,
    );
    second.id = "call-second".to_string();

    let Some(GuardAction::Reject(rejected)) = guard.action_for(&[first, second]) else {
        panic!("extra title calls should be rejected");
    };

    assert!(rejected.contains_key("call-second"));
}

#[test]
fn failed_substantive_work_closes_the_title_window() {
    let mut guard = SessionTitleGuard::new(SessionTitleRunPolicy::ExplicitHumanTask);
    let failed_read = call("read", r#"{"path":"missing.rs"}"#);
    guard.observe(&[ToolCallObservation::new(
        &failed_read,
        crate::output::ToolExecutionStatus::Failed,
    )]);
    let title = call(
        "set_session_title",
        r#"{"title":"Late title","episode_action":"new_topic"}"#,
    );

    assert!(matches!(
        guard.action_for(&[title]),
        Some(GuardAction::Reject(_))
    ));
}

#[test]
fn bare_continuation_disables_session_title_attempts() {
    assert_eq!(
        SessionTitleRunPolicy::for_human_prompt("continue"),
        SessionTitleRunPolicy::ContinuationOrAutomatic
    );
    assert_eq!(
        SessionTitleRunPolicy::for_human_prompt("fix it properly"),
        SessionTitleRunPolicy::ExplicitHumanTask
    );
}

#[test]
fn implementation_stall_guard_escalates_to_a_terminal_outcome() {
    let mut guard = ImplementationStallGuard::default();
    let mut transitions = Vec::new();
    for turn in 1..=IMPLEMENTATION_STALL_TERMINAL_TURNS {
        let decision = guard.observe_turn(&[stall_observation(
            "read",
            &format!(r#"{{"path":"src/file{turn}.rs"}}"#),
            crate::output::ToolExecutionStatus::Succeeded,
        )]);
        assert!(!decision.made_progress);
        if let Some(transition) = decision.transition {
            transitions.push((turn, transition.phase));
        }
    }
    assert_eq!(
        transitions,
        vec![
            (
                IMPLEMENTATION_STALL_FIRST_NUDGE_TURNS,
                ImplementationStallPhase::Nudge,
            ),
            (
                IMPLEMENTATION_STALL_RECOVERY_TURNS,
                ImplementationStallPhase::Recovery,
            ),
            (
                IMPLEMENTATION_STALL_TERMINAL_TURNS,
                ImplementationStallPhase::Stop,
            ),
        ]
    );
}

#[test]
fn implementation_stall_guard_resets_on_progress_and_rearms_nudges() {
    let mut guard = ImplementationStallGuard::default();
    for turn in 1..IMPLEMENTATION_STALL_FIRST_NUDGE_TURNS {
        assert!(
            guard
                .observe_turn(&[stall_observation(
                    "read",
                    &format!(r#"{{"path":"src/a{turn}.rs"}}"#),
                    crate::output::ToolExecutionStatus::Succeeded,
                )])
                .transition
                .is_none()
        );
    }
    let mut progress = stall_observation(
        "edit",
        r#"{"path":"src/a.rs"}"#,
        crate::output::ToolExecutionStatus::Succeeded,
    );
    progress.observe_result(
        &ToolOutput::Edit {
            summary: "edited src/a.rs".to_string(),
            diff: crate::diff::FileDiff {
                path: "src/a.rs".to_string(),
                status: crate::diff::DiffStatus::Modified,
                hunks: Vec::new(),
                truncated: false,
                old_size: Some(1),
                new_size: 2,
                added_lines: 1,
                removed_lines: 1,
                additional_files: Box::default(),
                net: None,
            },
        },
        Some(crate::tool::ToolEffectPolicy::SelfAuthorized),
    );
    let decision = guard.observe_turn(&[progress]);
    assert!(decision.made_progress);
    assert!(decision.transition.is_none());
    assert_eq!(guard.turns_without_progress, 0);
    for turn in 1..=IMPLEMENTATION_STALL_FIRST_NUDGE_TURNS {
        let transition = guard
            .observe_turn(&[stall_observation(
                "read",
                &format!(r#"{{"path":"src/b{turn}.rs"}}"#),
                crate::output::ToolExecutionStatus::Succeeded,
            )])
            .transition;
        if turn == IMPLEMENTATION_STALL_FIRST_NUDGE_TURNS {
            assert!(transition.is_some(), "reset must re-arm the first nudge");
        } else {
            assert!(transition.is_none());
        }
    }
}

#[test]
fn implementation_stall_guard_resets_when_background_work_starts() {
    let mut guard = ImplementationStallGuard {
        turns_without_progress: IMPLEMENTATION_STALL_FIRST_NUDGE_TURNS - 1,
        ..ImplementationStallGuard::default()
    };
    let mut observation = stall_observation(
        "bash",
        r#"{"command":"cargo test --locked","run_in_background":true}"#,
        crate::output::ToolExecutionStatus::Started,
    );
    observation.observe_result(
        &ToolOutput::BackgroundTaskStarted {
            task_id: "bg-1".to_string(),
            message: "Started background task bg-1".to_string(),
        },
        Some(crate::tool::ToolEffectPolicy::SelfAuthorized),
    );

    assert!(guard.observe_turn(&[observation]).made_progress);
    assert_eq!(guard.turns_without_progress, 0);
}

#[test]
fn implementation_stall_guard_ignores_failed_mutations() {
    // A *failed* edit is not progress: the repeated-read pathology includes
    // edits the model aborts or that bounce off validation.
    let mut guard = ImplementationStallGuard::default();
    for turn in 1..=IMPLEMENTATION_STALL_FIRST_NUDGE_TURNS {
        let transition = guard
            .observe_turn(&[stall_observation(
                "edit",
                &format!(r#"{{"path":"src/c{turn}.rs"}}"#),
                crate::output::ToolExecutionStatus::Failed,
            )])
            .transition;
        if turn == IMPLEMENTATION_STALL_FIRST_NUDGE_TURNS {
            assert!(transition.is_some());
        } else {
            assert!(
                transition.is_none(),
                "failed edits must count toward the stall"
            );
        }
    }
}

#[test]
fn implementation_stall_ignores_syntactic_command_variation() {
    let mut guard = ImplementationStallGuard::default();
    let mut stop_turn = None;
    for turn in 0..=IMPLEMENTATION_STALL_TERMINAL_TURNS {
        let mut observation = stall_observation(
            "bash",
            &format!(r#"{{"command":"printf ok # variation {turn}"}}"#),
            crate::output::ToolExecutionStatus::Succeeded,
        );
        observation.observe_result(
            &ToolOutput::Command {
                rendered: format!("command spelling {turn}"),
                stdout: format!("tests passed in {turn}.00s\n"),
                stderr: String::new(),
                exit_code: Some(0),
                timed_out: false,
                truncation: None,
            },
            Some(crate::tool::ToolEffectPolicy::SelfAuthorized),
        );
        let decision = guard.observe_turn(&[observation]);
        if turn == 0 {
            assert!(decision.made_progress, "the first result is new evidence");
        }
        if decision
            .transition
            .is_some_and(|transition| transition.phase == ImplementationStallPhase::Stop)
        {
            stop_turn = Some(turn);
        }
    }
    assert_eq!(stop_turn, Some(IMPLEMENTATION_STALL_TERMINAL_TURNS));
}

#[test]
fn implementation_stall_normalizes_equivalent_terminal_frames() {
    let evidence = |output_chars| {
        semantic_evidence_for_result(
            "terminal",
            &ToolOutput::untrusted_context(
                "terminal:pty-1",
                &format!(
                    "ID: pty-1\nSemantic version: 7\nStatus: running\nOutput: {output_chars} chars\nNormalized screen:\nworking"
                ),
            ),
            Some(crate::tool::ToolEffectPolicy::LocalState),
        )
    };

    assert_eq!(
        evidence(120).map(|evidence| evidence.fingerprint),
        evidence(9_999).map(|evidence| evidence.fingerprint),
    );
}

#[test]
fn implementation_stall_new_diagnostic_resets_but_repeat_does_not() {
    let diagnostic = |text: &str| {
        let mut observation = stall_observation(
            "diagnostics",
            r#"{"path":"src/main.rs"}"#,
            crate::output::ToolExecutionStatus::Succeeded,
        );
        observation.observe_result(
            &ToolOutput::Text(text.to_string()),
            Some(crate::tool::ToolEffectPolicy::SelfAuthorized),
        );
        observation
    };
    let mut guard = ImplementationStallGuard::default();

    assert!(guard.observe_turn(&[diagnostic("error E1")]).made_progress);
    assert!(!guard.observe_turn(&[diagnostic("error E1")]).made_progress);
    assert_eq!(guard.turns_without_progress, 1);
    assert!(guard.observe_turn(&[diagnostic("error E2")]).made_progress);
    assert_eq!(guard.turns_without_progress, 0);
}

#[test]
fn implementation_stall_credits_new_experiments_after_evidence_cache_fills() {
    let experiment = |index| {
        let mut observation = stall_observation(
            "bash",
            r#"{"command":"probe archive format"}"#,
            crate::output::ToolExecutionStatus::Succeeded,
        );
        observation.observe_result(
            &ToolOutput::Command {
                rendered: String::new(),
                stdout: format!("archive probe {index}: decoded header offset {index}\n"),
                stderr: String::new(),
                exit_code: Some(0),
                timed_out: false,
                truncation: None,
            },
            Some(crate::tool::ToolEffectPolicy::SelfAuthorized),
        );
        observation
    };
    let mut guard = ImplementationStallGuard::default();
    let experiments = IMPLEMENTATION_STALL_EVIDENCE_LIMIT * 3;
    for index in 0..experiments {
        let decision = guard.observe_turn(&[experiment(index)]);
        assert!(
            decision.made_progress,
            "novel experiment {index} was discarded"
        );
        assert!(decision.transition.is_none());
        assert_eq!(guard.turns_without_progress, 0);
        assert!(guard.seen_evidence.len() <= IMPLEMENTATION_STALL_EVIDENCE_LIMIT);
        assert_eq!(guard.seen_evidence.len(), guard.evidence_order.len());
    }
    // Cache rollover must not disable repeated-result/A-B loop protection.
    for turn in 1..=IMPLEMENTATION_STALL_TERMINAL_TURNS {
        let decision = guard.observe_turn(&[experiment(experiments - 1 - turn % 2)]);
        assert!(!decision.made_progress);
        assert_eq!(guard.turns_without_progress, turn);
        if turn == IMPLEMENTATION_STALL_TERMINAL_TURNS {
            assert_eq!(
                decision.transition.unwrap().phase,
                ImplementationStallPhase::Stop
            );
        }
    }
    guard.reset();
    assert!(guard.seen_evidence.is_empty());
    assert!(guard.evidence_order.is_empty());
    assert!(
        guard
            .observe_turn(&[experiment(experiments - 1)])
            .made_progress
    );
}

#[test]
fn implementation_stall_terminates_cycle_larger_than_recent_cache() {
    let diagnostic = |index| {
        let mut observation = stall_observation(
            "bash",
            r#"{"command":"probe"}"#,
            crate::output::ToolExecutionStatus::Succeeded,
        );
        observation.observe_result(
            &ToolOutput::Command {
                rendered: String::new(),
                stdout: format!("probe {index}"),
                stderr: String::new(),
                exit_code: Some(0),
                timed_out: false,
                truncation: None,
            },
            Some(crate::tool::ToolEffectPolicy::SelfAuthorized),
        );
        observation
    };
    let mut guard = ImplementationStallGuard::default();
    let cycle = (0..IMPLEMENTATION_STALL_EVIDENCE_LIMIT + 1)
        .map(diagnostic)
        .collect::<Vec<_>>();
    for observation in &cycle {
        assert!(
            guard
                .observe_turn(std::slice::from_ref(observation))
                .made_progress
        );
    }
    for (index, observation) in cycle
        .iter()
        .cycle()
        .take(IMPLEMENTATION_STALL_TERMINAL_TURNS)
        .enumerate()
    {
        let decision = guard.observe_turn(std::slice::from_ref(observation));
        assert!(!decision.made_progress);
        if index + 1 == IMPLEMENTATION_STALL_TERMINAL_TURNS {
            assert_eq!(
                decision.transition.unwrap().phase,
                ImplementationStallPhase::Stop
            );
        }
    }
    guard.reset();
    assert!(guard.turn_history.is_empty());
    assert!(guard.observe_turn(&cycle[..1]).made_progress);

    // A repeated oversized batch must not churn the exact cache either.
    guard.reset();
    assert!(guard.observe_turn(&cycle).made_progress);
    let reversed = cycle.into_iter().rev().collect::<Vec<_>>();
    for _ in 0..IMPLEMENTATION_STALL_TERMINAL_TURNS {
        assert!(!guard.observe_turn(&reversed).made_progress);
    }
    assert_eq!(
        guard.turns_without_progress,
        IMPLEMENTATION_STALL_TERMINAL_TURNS
    );
    assert_eq!(
        guard.turn_history.len(),
        IMPLEMENTATION_STALL_TURN_HISTORY_WORDS
    );
}

#[test]
fn todo_progress_requires_resolution_not_rewording_or_removal() {
    let pending = TodoItem {
        content: "fix the guard".to_string(),
        status: crate::todo::TodoStatus::InProgress,
    };
    let completed = TodoItem {
        status: crate::todo::TodoStatus::Completed,
        ..pending.clone()
    };
    let reworded = TodoItem {
        content: "work on something else".to_string(),
        status: crate::todo::TodoStatus::Completed,
    };

    assert!(todo_resolution_made_progress(
        std::slice::from_ref(&pending),
        &[completed]
    ));
    assert!(!todo_resolution_made_progress(
        std::slice::from_ref(&pending),
        &[reworded]
    ));
    assert!(!todo_resolution_made_progress(
        std::slice::from_ref(&pending),
        &[]
    ));
}

#[test]
fn inspection_guard_trips_on_identical_consecutive_reads() {
    let mut guard = RepeatedInspectionGuard::default();
    let batch = [call("read", r#"{"path":"a.rs"}"#)];
    assert!(guard.action_for(&batch).is_none()); // turn 1
    assert!(guard.action_for(&batch).is_none()); // turn 2
    assert!(guard.action_for(&batch).is_none()); // turn 3
    assert!(is_reject(guard.action_for(&batch))); // turn 4 → reject
}

#[test]
fn inspection_guard_allows_one_retry_then_stops_a_second_loop() {
    let mut guard = RepeatedInspectionGuard::default();
    let batch = [call("read", r#"{"path":"a.rs"}"#)];
    for _ in 0..STRUCTURED_READ_REPEAT_TURN_LIMIT {
        assert!(guard.action_for(&batch).is_none());
    }
    assert!(is_reject(guard.action_for(&batch)));
    assert!(
        guard.action_for(&batch).is_none(),
        "the rejected inspection must have a non-terminal escape hatch"
    );
    for _ in 1..STRUCTURED_READ_REPEAT_TURN_LIMIT {
        assert!(guard.action_for(&batch).is_none());
    }
    assert!(matches!(
        guard.action_for(&batch),
        Some(RepeatedInspectionAction::Stop(_))
    ));
}

#[test]
fn changed_file_version_resets_both_reread_guards() {
    let batch = [call("read", r#"{"path":"a.rs"}"#)];
    let unchanged = ReadTargetVersions::assume_unchanged(&batch);
    let changed = ReadTargetVersions {
        file_targets: unchanged.file_targets.clone(),
        unchanged_targets: HashSet::new(),
        excluded_targets: HashSet::new(),
    };

    let mut inspection = RepeatedInspectionGuard::default();
    for _ in 0..STRUCTURED_READ_REPEAT_TURN_LIMIT {
        assert!(
            inspection
                .action_for_with_versions(&batch, &unchanged)
                .is_none()
        );
    }
    assert!(
        inspection
            .action_for_with_versions(&batch, &changed)
            .is_none(),
        "a changed file is a new inspection, even with identical arguments"
    );

    let mut storm = ReadStormGuard::default();
    for _ in 0..READ_STORM_TARGET_TURN_LIMIT {
        assert!(storm.action_for_with_versions(&batch, &unchanged).is_none());
    }
    assert!(
        storm.action_for_with_versions(&batch, &changed).is_none(),
        "a changed file version must reset the per-path turn count"
    );
    for _ in 1..READ_STORM_TARGET_TURN_LIMIT {
        assert!(storm.action_for_with_versions(&batch, &unchanged).is_none());
    }
    assert!(is_storm_reject(
        storm.action_for_with_versions(&batch, &unchanged)
    ));
}

#[test]
fn file_read_variants_share_repeat_and_path_storm_guards() {
    for (name, arguments) in [
        (
            "read_region",
            r#"{"path":"src/review.rs","start_line":455,"end_line":570}"#,
        ),
        (
            "read_symbol",
            r#"{"path":"src/review.rs","query":"self_review_prompt"}"#,
        ),
        ("bash", r#"{"command":"cat src/review.rs"}"#),
    ] {
        let batch = [call(name, arguments)];
        let mut repeat_guard = RepeatedInspectionGuard::default();
        for _ in 0..STRUCTURED_READ_REPEAT_TURN_LIMIT {
            assert!(repeat_guard.action_for(&batch).is_none());
        }
        assert!(is_reject(repeat_guard.action_for(&batch)));

        let mut storm_guard = ReadStormGuard::default();
        for _ in 0..READ_STORM_TARGET_TURN_LIMIT {
            assert!(storm_guard.action_for(&batch).is_none());
        }
        assert!(is_storm_reject(storm_guard.action_for(&batch)));
    }

    let redirect = [call(
        "bash",
        r#"{"command":"cat src/review.rs > /tmp/review.rs"}"#,
    )];
    assert!(
        repeated_inspection_signature(&redirect).is_none(),
        "a shell command with redirection must not be classified as a read-only file inspection"
    );
    assert!(read_storm_targets(&redirect).is_empty());
}

#[test]
fn repeated_failure_guard_allows_one_retry_then_rejects_and_stops() {
    let mut guard = RepeatedFailureGuard::default();
    let first = call("bash", r#"{"command":"cargo test --locked"}"#);
    assert!(guard.action_for(std::slice::from_ref(&first)).is_none());
    guard.observe(
        &[ToolCallObservation::new(
            &first,
            crate::output::ToolExecutionStatus::Failed,
        )],
        false,
    );

    let retry = call("bash", r#"{"command":"cargo test --locked"}"#);
    assert!(
        guard.action_for(std::slice::from_ref(&retry)).is_none(),
        "one identical retry may recover from a transient failure"
    );
    guard.observe(
        &[ToolCallObservation::new(
            &retry,
            crate::output::ToolExecutionStatus::Failed,
        )],
        false,
    );

    let rejected = call("bash", r#"{"command":"cargo test --locked"}"#);
    assert!(is_failure_reject(
        guard.action_for(std::slice::from_ref(&rejected))
    ));
    guard.observe(
        &[ToolCallObservation::new(
            &rejected,
            crate::output::ToolExecutionStatus::Failed,
        )],
        false,
    );

    let ignored = call("bash", r#"{"command":"cargo test --locked"}"#);
    assert!(matches!(
        guard.action_for(&[ignored]),
        Some(RepeatedFailureAction::Stop(_))
    ));
}

#[test]
fn repeated_failure_guard_does_not_treat_failed_mutation_as_progress() {
    let mut guard = RepeatedFailureGuard::default();
    for _ in 0..REPEATED_FAILED_CALL_LIMIT {
        let edit = call(
            "edit",
            r#"{"path":"a.rs","old_string":"missing","new_string":"fixed"}"#,
        );
        assert!(guard.action_for(std::slice::from_ref(&edit)).is_none());
        guard.observe(
            &[ToolCallObservation::new(
                &edit,
                crate::output::ToolExecutionStatus::Failed,
            )],
            false,
        );
    }
    let repeated = call(
        "edit",
        r#"{"path":"a.rs","old_string":"missing","new_string":"fixed"}"#,
    );
    assert!(is_failure_reject(
        guard.action_for(std::slice::from_ref(&repeated))
    ));
}

#[test]
fn inspection_guard_trips_on_alternating_read_and_git() {
    // The model alternated `read` and `git status` as separate
    // turns, so the old last-signature-only guard reset every turn and never
    // fired. The recent-window makes the cycle trip.
    let mut guard = RepeatedInspectionGuard::default();
    let read = [call("read", r#"{"path":"parser.rs","offset":220}"#)];
    let git = [call("git", r#"{"op":"status"}"#)];
    assert!(guard.action_for(&read).is_none()); // t1 read (new)
    assert!(guard.action_for(&git).is_none()); // t2 git (new)
    assert!(guard.action_for(&read).is_none()); // t3 read (repeat) turns=2
    assert!(is_reject(guard.action_for(&git))); // t4 git (repeat) turns=3
}

#[test]
fn inspection_guard_ignores_distinct_exploration() {
    // Reading a fresh file each turn is legitimate research, not a loop.
    let mut guard = RepeatedInspectionGuard::default();
    for path in ["a.rs", "b.rs", "c.rs", "d.rs", "e.rs", "f.rs", "g.rs"] {
        let batch = [call("read", &format!(r#"{{"path":"{path}"}}"#))];
        assert!(
            guard.action_for(&batch).is_none(),
            "distinct reads must not trip: {path}"
        );
    }
}

#[test]
fn inspection_guard_resets_after_a_mutation_turn() {
    let mut guard = RepeatedInspectionGuard::default();
    let read = [call("read", r#"{"path":"a.rs"}"#)];
    let edit = [call(
        "edit",
        r#"{"path":"a.rs","old_string":"x","new_string":"y"}"#,
    )];
    guard.action_for(&read);
    guard.action_for(&read);
    guard.action_for(&read);
    // A mutation (non-inspection) turn is progress → the guard resets.
    assert!(guard.action_for(&edit).is_none());
    assert!(guard.action_for(&read).is_none());
    assert!(guard.action_for(&read).is_none());
    assert!(guard.action_for(&read).is_none());
    assert!(is_reject(guard.action_for(&read)));
}

#[test]
fn read_storm_guard_trips_across_mixed_review_turns() {
    let mut guard = ReadStormGuard::default();
    for turn in 0..READ_STORM_TARGET_TURN_LIMIT {
        let calls = [
            call(
                "read",
                &format!(r#"{{"path":"src/tool/agent.rs","offset":{}}}"#, 300 + turn),
            ),
            call("agent", r#"{"agent":"review","prompt":"check"}"#),
        ];
        assert!(
            guard.action_for(&calls).is_none(),
            "turn {turn} should stay below the storm limit"
        );
    }

    let rejected =
        guard.action_for(&[call("read", r#"{"path":"src/tool/agent.rs","offset":480}"#)]);
    assert!(
        is_storm_reject(rejected),
        "same-path shifted reads should trip even when earlier turns included agent calls"
    );
}

#[test]
fn read_storm_guard_counts_file_scoped_grep_as_the_same_target() {
    let path = "src/storage/workspace_locks.rs";
    let turns = [
        call("read", &format!(r#"{{"path":"{path}"}}"#)),
        call(
            "grep",
            &format!(r#"{{"path":"{path}","pattern":"fn refresh"}}"#),
        ),
        call(
            "grep",
            &format!(r#"{{"path":"{path}","pattern":"safety_margin"}}"#),
        ),
    ];
    let mut guard = ReadStormGuard::default();
    for tool_call in turns {
        assert!(guard.action_for(&[tool_call]).is_none());
    }

    let rejected = guard.action_for(&[call(
        "read_region",
        &format!(r#"{{"path":"{path}","start_line":405,"end_line":495}}"#),
    )]);
    assert!(
        is_storm_reject(rejected),
        "session 78 alternated reads and file-scoped greps to evade the per-path guard"
    );
}

#[test]
fn read_storm_guard_ignores_excluded_search_targets() {
    let grep = call("grep", r#"{"path":"src","pattern":"workspace_lock"}"#);
    let target = read_storm_target(&grep).expect("grep path should have a target");
    let versions = ReadTargetVersions {
        excluded_targets: HashSet::from([target]),
        ..Default::default()
    };
    let mut guard = ReadStormGuard::default();

    for _ in 0..READ_STORM_TARGET_TURN_LIMIT + 2 {
        assert!(
            guard
                .action_for_with_versions(std::slice::from_ref(&grep), &versions)
                .is_none(),
            "directory-wide searches must remain available"
        );
    }
}

#[test]
fn read_storm_guard_allows_redirect_before_returning_to_target() {
    let target = call("read_region", r#"{"path":"src/tui/run/event_loop.rs"}"#);
    let redirect = call(
        "symbol_search",
        r#"{"path":"src/tui/run/event_loop.rs","query":"RuntimeEventDrainDeps"}"#,
    );
    let mut guard = ReadStormGuard::default();

    for _ in 0..READ_STORM_TARGET_TURN_LIMIT {
        assert!(guard.action_for(std::slice::from_ref(&target)).is_none());
    }
    assert!(is_storm_reject(
        guard.action_for(std::slice::from_ref(&target))
    ));
    assert!(guard.action_for(&[redirect]).is_none());
    assert!(
        guard.action_for(&[target]).is_none(),
        "following the redirect must clear the rejection strike"
    );
}

#[test]
fn read_storm_guard_allows_one_retry_then_stops_a_second_loop() {
    let target = call("read", r#"{"path":"src/tool/agent.rs"}"#);
    let mut guard = ReadStormGuard::default();

    for _ in 0..READ_STORM_TARGET_TURN_LIMIT {
        assert!(guard.action_for(std::slice::from_ref(&target)).is_none());
    }
    assert!(is_storm_reject(
        guard.action_for(std::slice::from_ref(&target))
    ));
    assert!(
        guard.action_for(std::slice::from_ref(&target)).is_none(),
        "an explicit retry must restart the target budget instead of stopping the run"
    );
    for _ in 1..READ_STORM_TARGET_TURN_LIMIT {
        assert!(guard.action_for(std::slice::from_ref(&target)).is_none());
    }
    assert!(matches!(
        guard.action_for(&[target]),
        Some(ReadStormAction::Stop(_))
    ));
}

#[test]
fn read_storm_guard_decays_when_path_is_not_seen() {
    let mut guard = ReadStormGuard::default();
    for _ in 0..READ_STORM_TARGET_TURN_LIMIT {
        assert!(
            guard
                .action_for(&[call("read", r#"{"path":"src/tool/agent.rs"}"#)])
                .is_none()
        );
    }
    for _ in 0..READ_STORM_TARGET_TURN_LIMIT {
        assert!(
            guard
                .action_for(&[call("read", r#"{"path":"src/other.rs"}"#)])
                .is_none()
        );
    }
    assert!(
        guard
            .action_for(&[call("read", r#"{"path":"src/tool/agent.rs"}"#)])
            .is_none(),
        "a path that has not been seen for several turns should decay instead of tripping"
    );
}

#[test]
fn read_storm_rejection_only_blocks_the_stormed_target() {
    let stormed = HashSet::from(["read src/tool/agent.rs".to_string()]);
    let rejections = ToolDecisions {
        read_storm: Some(stormed),
        ..Default::default()
    };

    // The stormed file is blocked, and the message names that file.
    let blocked = rejections
        .message_for(&call(
            "read",
            r#"{"path":"src/tool/agent.rs","offset":480}"#,
        ))
        .expect("stormed target should be rejected");
    assert!(blocked.contains("src/tool/agent.rs"), "message: {blocked}");
    assert!(blocked.contains("symbol_search"), "message: {blocked}");
    assert!(blocked.contains("read_symbol"), "message: {blocked}");
    assert!(
        blocked.contains("RuntimeEventDrainDeps"),
        "message should include a concrete navigation example: {blocked}"
    );

    // A sibling read of a *different* file in the same batch passes through
    // instead of inheriting the stormed file's message.
    assert_eq!(
        rejections.message_for(&call("read", r#"{"path":"src/other.rs"}"#)),
        None
    );
    // Non-read tools and non-diff git ops are never storm-limited.
    assert_eq!(
        rejections.message_for(&call("git", r#"{"op":"status"}"#)),
        None
    );
    assert_eq!(rejections.message_for(&call("plan_findings", "{}")), None);
    assert_eq!(
        rejections.message_for(&call("agent", r#"{"agent":"review","prompt":"x"}"#)),
        None
    );
}

#[test]
fn mutation_paths_reads_single_write_path() {
    let paths = mutation_paths(&call("write", r#"{"path":"src/lib.rs","content":"x"}"#));
    assert_eq!(paths, vec!["src/lib.rs"]);
    let repaired = call(
        "write",
        r#""{\"file_path\":\"[lib](src/lib.rs)\",\"content\":\"x\"}""#,
    );
    assert_eq!(mutation_paths(&repaired), paths);
    assert_eq!(scoped_instruction_paths(&repaired), paths);
}

#[test]
fn bash_keeps_inspection_output_but_compacts_builds() {
    // Inspection commands whose stdout is the evidence: keep it whole even
    // when it is huge.
    for command in [
        "git status --porcelain",
        "git diff --stat",
        "git show HEAD",
        "git log --oneline -5",
        "cargo test --locked",
        "python3 - <<'PY'\nprint(1)\nPY",
        "sqlite3 db.sqlite \"SELECT 1\"",
        "jq '.foo' file.json",
        "grep needle src",
    ] {
        assert!(
            bash_command_should_keep_output(command),
            "should keep output for: {command}"
        );
    }

    // Build noise and non-inspection git ops carry no keep-whole override:
    // they stay verbatim while small and are excerpted only above the
    // size threshold.
    for command in [
        "cargo build",
        "git commit -m wip",
        "git push",
        "npm run build",
    ] {
        assert!(
            !bash_command_should_keep_output(command),
            "no keep-whole override expected for: {command}"
        );
    }
}

#[tokio::test]
async fn todowrite_only_compacts_receipts_that_echo_the_model_request() {
    use crate::output::ToolExecutionStatus::{Failed, Succeeded};
    let fixture = crate::tool::test_utils::TestFixture::new();
    let registry = Arc::new(ToolRegistry::new());
    let mut agent = Agent::new(
        Box::new(SchemaRecordingProvider {
            tools: Default::default(),
            failure: None,
        }),
        registry.clone(),
        registry,
        fixture.read_tracker.clone(),
        String::new(),
        fixture.project_root.clone(),
    )
    .unwrap();
    let sink: SharedSink = Arc::new(SilentSink);
    let args = r#"{"todos":[{"content":"Read","status":"completed"},{"content":"Edit","status":"in_progress"}]}"#;
    let receipt = "Todo list updated:\n- [Completed] Read\n- [InProgress] Edit";
    let annotated = format!("{receipt}\nHook warning");
    let changed = receipt.replace("Edit", "Different task");
    let removed = format!("Removed 1 open task\nTest\n\n{receipt}");
    for (index, (status, body, expected)) in [
        (Succeeded, receipt, "Todo list updated."),
        (Failed, receipt, receipt),
        (Succeeded, annotated.as_str(), annotated.as_str()),
        (Succeeded, changed.as_str(), changed.as_str()),
        (Succeeded, removed.as_str(), removed.as_str()),
    ]
    .into_iter()
    .enumerate()
    {
        let mut update = call("todowrite", args);
        update.id = format!("tasks-{index}");
        let assistant = build_assistant_message(&StreamedResponse {
            tool_calls: vec![update.clone()],
            ..Default::default()
        })
        .unwrap();
        let request = serde_json::to_value(&assistant).unwrap();
        assert_eq!(request["tool_calls"][0]["function"]["arguments"], args);
        agent.push_message(assistant);
        agent
            .apply_tool_result(
                ToolCallResult {
                    denial: None,
                    call: update.clone(),
                    output: ToolOutput::Text(body.to_owned()),
                    status,
                    targets: MutationTargets::default(),
                    execution: None,
                    changes: None,
                },
                &sink,
                ToolResultBatchContext {
                    deferred: &mut DeferredTurnMessages::default(),
                    successful_rust_edits: &mut Vec::new(),
                },
            )
            .await
            .unwrap();
        assert_eq!(
            try_message_content_string(agent.messages.last().unwrap()).as_deref(),
            Some(expected)
        );
        assert!(matches!(
            &agent.tool_context_details[&update.id].result,
            ToolContextResult::Text { rendered } if rendered == body
        ));
    }
}

fn command_output(truncation: Option<crate::tool::OutputTruncationContext>) -> ToolOutput {
    ToolOutput::Command {
        rendered: String::new(),
        stdout: String::new(),
        stderr: String::new(),
        exit_code: Some(0),
        timed_out: false,
        truncation,
    }
}

/// `rustc --version` was stubbed to "output compacted" and
/// the model spent eight turns smuggling the version string through xxd,
/// /tmp, and a scratch file. Small successful output must reach the model
/// verbatim no matter what the command was.
#[test]
fn small_successful_command_output_stays_verbatim() {
    let rendered = "rustc 1.96.1 (31fca3adb 2026-06-26)\n\n[Command summary]\ncommand: rustc --version\nexit_code: 0\n";
    let compacted = compact_successful_command_model_content(
        &call("bash", r#"{"command":"rustc --version"}"#),
        &command_output(None),
        rendered,
        true,
    );
    assert_eq!(compacted, None, "small output must never be stubbed");

    // Small build output too — no command-name amputation.
    let compacted = compact_successful_command_model_content(
        &call("bash", r#"{"command":"cargo build"}"#),
        &command_output(None),
        rendered,
        true,
    );
    assert_eq!(compacted, None);
}

#[test]
fn huge_successful_command_output_is_excerpted_head_and_tail() {
    let mut body = String::new();
    for line_number in 0..2_000 {
        body.push_str(&format!("build log line {line_number}\n"));
    }
    let rendered = format!(
        "{body}\n[Command summary]\ncommand: cargo build\nexit_code: 0\nlast_output:\nbuild log line 1999"
    );
    let compacted = compact_successful_command_model_content(
        &call("bash", r#"{"command":"cargo build"}"#),
        &command_output(None),
        &rendered,
        true,
    )
    .expect("output above the size threshold is excerpted");

    assert!(compacted.starts_with("build log line 0"), "{compacted}");
    assert!(compacted.contains("output chars elided"), "{compacted}");
    assert!(compacted.contains("build log line 1999"), "{compacted}");
    assert!(
        compacted.contains("[Command summary]"),
        "summary footer must survive verbatim: {compacted}"
    );
    assert!(
        !compacted.contains("transcript card"),
        "must never point the model at a UI-only surface: {compacted}"
    );
    assert!(
        compacted.chars().count() < rendered.chars().count() / 2,
        "excerpting should reclaim most of the output"
    );

    // The keep-whole override still protects huge inspection payloads.
    let kept = compact_successful_command_model_content(
        &call("bash", r#"{"command":"grep -r needle src"}"#),
        &command_output(None),
        &rendered,
        true,
    );
    assert_eq!(
        kept, None,
        "inspection output is kept whole regardless of size"
    );
}

/// Harness for the watcher tests: a runner whose provider future never
/// resolves, plus one tracked run parked on it forever with its own,
/// never-cancelled token (standing in for a detached subagent whose token
/// is not a child of the parent run's).
async fn parked_subagent_run() -> (
    crate::tool::SubagentRunner,
    Arc<crate::subagent::SubagentRegistry>,
    String,
) {
    let factory: crate::tool::SubagentProviderFactory =
        Arc::new(|_agent, _chain| Box::pin(std::future::pending()));
    let subagents = Arc::new(crate::subagent::SubagentRegistry::new());
    let runner = crate::tool::SubagentRunner::new(
        factory,
        Arc::new(ToolRegistry::new()),
        Arc::new(ToolRegistry::new()),
        crate::tool::ReadTracker::new(),
        Arc::new(crate::tool::ProjectInfoRuntime::new(None)),
        subagents.clone(),
        std::env::temp_dir(),
    );
    tokio::spawn({
        let runner = runner.clone();
        async move {
            runner
                .run_self_review(
                    "self-review-test",
                    "instructions",
                    "wait",
                    Arc::new(ToolRegistry::new()),
                    CancellationToken::new(),
                    crate::tool::SelfReviewRunOptions::default(),
                )
                .await
        }
    });
    // One yield lets the spawned run register itself and park on the
    // never-resolving provider future.
    tokio::task::yield_now().await;
    let subtask_id = subagents
        .list()
        .into_iter()
        .next()
        .expect("run should be registered")
        .id;
    (runner, subagents, subtask_id.to_string())
}

#[tokio::test]
async fn cancel_watcher_drop_sweeps_subagents_when_cancel_races_run_exit() {
    // Regression: the parent run can observe cancellation and exit before
    // the watcher task is ever scheduled. Dropping the watcher used to
    // just abort that task, silently skipping the sweep — a subagent whose
    // token is not a child of the parent's then kept running forever after
    // "Run interrupted".
    let (runner, subagents, subtask_id) = parked_subagent_run().await;

    let token = CancellationToken::new();
    let watcher = SubagentCancelWatcher::spawn(Some(runner), token.clone());
    // No await between spawn, cancel, and drop: on the current-thread test
    // runtime the watcher task cannot have been polled, so only the Drop
    // sweep can stop the parked run.
    token.cancel();
    drop(watcher);

    assert_eq!(
        subagents
            .snapshot(&subtask_id)
            .expect("run should be registered")
            .status,
        crate::subagent::SubagentStatus::Cancelled,
        "dropping a cancelled watcher must sweep running subagents"
    );
}

#[tokio::test]
async fn foreground_interrupt_leaves_detached_subagents_running() {
    let (runner, subagents, subtask_id) = parked_subagent_run().await;

    let cancellation = RunCancellation::split();
    let watcher = SubagentCancelWatcher::spawn(
        Some(runner.clone()),
        cancellation.detached_subagents_token(),
    );
    cancellation.interrupt_foreground();
    drop(watcher);

    assert_eq!(
        subagents
            .snapshot(&subtask_id)
            .expect("run should be registered")
            .status,
        crate::subagent::SubagentStatus::Running,
        "a foreground-only interrupt must not stop detached subagents"
    );
    runner.cancel_all_running();
}

#[test]
fn split_cancellation_interrupts_only_foreground_channel() {
    let cancellation = RunCancellation::split();

    cancellation.interrupt_foreground();

    assert_eq!(
        (
            cancellation.foreground_token().is_cancelled(),
            cancellation.detached_subagents_token().is_cancelled(),
        ),
        (true, false)
    );
}

#[test]
fn auto_background_resolver_honors_complete_bash_arguments() {
    use crate::verification::{CheckHistory, PastCheck, PastOutcome};
    let history = CheckHistory::new([("npm test", 90), ("npm run lint", 4)].iter().flat_map(
        |(command, secs)| {
            std::iter::repeat_n(
                PastCheck {
                    command: (*command).to_string(),
                    outcome: PastOutcome::Passed,
                    duration: Some(Duration::from_secs(*secs)),
                },
                3,
            )
        },
    ));
    let eligible = |arguments: &str, enabled: bool, verification_active: bool| {
        !resolve_auto_background_verification_calls(
            &[ToolCall {
                id: "call-1".to_string(),
                name: "bash".to_string(),
                arguments: arguments.to_string(),
            }],
            &history,
            enabled,
            verification_active,
        )
        .is_empty()
    };

    for arguments in [
        r#"{"command":"cargo test --locked","run_in_background":true}"#,
        r#"{"command":"cargo test --locked","run_in_background":false}"#,
        r#"{"command":"cargo test --locked","escape_sandbox":true}"#,
        r#"{"command":"cargo test --locked","interactive":true}"#,
        r#"{"command":"cargo test --locked","parallel":true}"#,
        r#"{"command":"cargo test --locked","run_in_background":true,"escape_sandbox":true}"#,
        r#"{"command":"cargo check --locked"}"#,
        r#"{"command":"npm run lint"}"#,
        r#"{"command":"npm test","run_in_background":false}"#,
        r#"{"command":"cargo test && echo done"}"#,
        r#"{"command":"cargo test $(touch .pwned)"}"#,
        r#"{"command":"time -o timings cargo test"}"#,
    ] {
        assert!(!eligible(arguments, true, false), "{arguments}");
    }

    for arguments in [
        r#"{"command":"cargo test --locked"}"#,
        r#"{"command":"npm test"}"#,
        r#"{"command":"time env RUST_BACKTRACE=1 cargo test --locked"}"#,
        r#"{"command":"cargo clippy --all-targets --all-features -- -D warnings","parallel":false}"#,
        r#"{"command":"cargo build --release --locked","escape_sandbox":false}"#,
    ] {
        assert!(eligible(arguments, true, false), "{arguments}");
    }
    assert!(!eligible(
        r#"{"command":"cargo test --locked"}"#,
        false,
        false
    ));
    assert!(!eligible(
        r#"{"command":"cargo test --locked"}"#,
        true,
        true
    ));
}

#[tokio::test]
async fn only_resolver_selected_calls_are_rewritten_and_labelled() {
    let calls = [
        ToolCall {
            id: "auto".to_string(),
            name: "bash".to_string(),
            arguments: r#"{"command":"cargo test --locked"}"#.to_string(),
        },
        ToolCall {
            id: "foreground".to_string(),
            name: "bash".to_string(),
            arguments: r#"{"command":"cargo test --locked","run_in_background":false}"#.to_string(),
        },
        ToolCall {
            id: "explicit-background".to_string(),
            name: "bash".to_string(),
            arguments: r#"{"command":"cargo test --locked","run_in_background":true}"#.to_string(),
        },
    ];
    let history = crate::verification::CheckHistory::default();
    let selected = resolve_auto_background_verification_calls(&calls, &history, true, false);
    assert_eq!(selected, HashSet::from(["auto".to_string()]));

    let mut registry = ToolRegistry::new();
    registry.register(Arc::new(BackgroundModeProbeTool));
    let registry = Arc::new(registry);
    let mut results = Vec::new();
    for call in calls {
        let ToolCallResult { output, status, .. } = Agent::execute_single_tool_call(
            ToolCallEnv {
                mutation_scope: None,
                command_scope: None,
                background_wakes: None,
                tool_registry: registry.clone(),
                tool_decisions: &ToolDecisions {
                    auto_background: selected.clone(),
                    ..ToolDecisions::default()
                },
                sink: Arc::new(crate::output::StdoutSink),
                cancellation_token: CancellationToken::new(),
                hooks: Arc::new(crate::hooks::HookEngine::disabled()),
                tool_origin: None,
                max_tool_duration: None,
                child_budget: Default::default(),
                delegation_cancellation: None,
                timing: std::sync::Arc::new(crate::timing::TimingLedger::system(
                    crate::timing::TimingPolicy::ActiveCompute,
                )),
            },
            call,
            false,
        )
        .await;
        results.push((output, status));
    }

    assert!(matches!(
        &results[0],
        (ToolOutput::BackgroundTaskStarted { message, .. }, crate::output::ToolExecutionStatus::Started)
            if message.starts_with("Auto-promoted known slow verification")
    ));
    assert!(matches!(
        &results[1],
        (ToolOutput::Text(message), crate::output::ToolExecutionStatus::Succeeded)
            if message == "foreground"
    ));
    assert!(matches!(
        &results[2],
        (ToolOutput::BackgroundTaskStarted { message, .. }, crate::output::ToolExecutionStatus::Started)
            if !message.contains("Auto-promoted")
    ));
}
