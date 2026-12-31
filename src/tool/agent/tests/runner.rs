use super::*;

#[tokio::test]
async fn batch_setup_defers_specialized_inspectors_only_for_builtin_writers() {
    let tools = sub_registry_with(&["read", "git", "read_symbol", "write", "edit", "bash"]);
    let runner = test_runner(tools.clone());
    for label in ["custom", "batch"] {
        let mut spec = test_run_spec(
            label,
            "Work in one module.",
            "Implement it.",
            tools.clone(),
            custom_subagent_limits(None),
        );
        spec.batch_task = Some("module".into());
        let (answer, _, turns, _) = runner.run_new(spec, CancellationToken::new()).await;
        answer.unwrap();
        let names = &turns[0].tool_schema_names;
        if label == "batch" {
            assert_eq!(names, &["read", "write", "edit", "bash", "discover_tools"]);
        } else {
            assert_eq!(*names, tools.names().collect::<Vec<_>>());
        }
    }
}

#[tokio::test]
async fn delegated_runs_can_load_a_skill_listed_in_their_system_prompt() {
    struct SkillProvider {
        expected_tools: Vec<&'static str>,
        called: std::sync::atomic::AtomicBool,
    }

    #[async_trait]
    impl crate::provider::test_utils::ScriptedProvider for SkillProvider {
        async fn stream(
            &self,
            messages: &[ChatCompletionRequestMessage],
            tools: &[ChatCompletionTool],
            _cancellation: CancellationToken,
            _sink: SharedSink,
        ) -> crate::provider::ProviderResult<StreamedResponse> {
            let ChatCompletionRequestMessage::System(system) = &messages[0] else {
                panic!("expected the delegated system prompt");
            };
            let async_openai::types::chat::ChatCompletionRequestSystemMessageContent::Text(prompt) =
                &system.content
            else {
                panic!("expected a text prompt");
            };
            let schemas: Vec<_> = tools
                .iter()
                .map(|tool| tool.function.name.as_str())
                .collect();
            let inventory = prompt
                .split_once("## Available tools\n")
                .unwrap()
                .1
                .lines()
                .next()
                .unwrap();
            assert_eq!(schemas, self.expected_tools);
            assert_eq!(
                inventory
                    .split(", ")
                    .map(|name| name.trim_matches('`'))
                    .collect::<Vec<_>>(),
                schemas,
            );
            assert!(prompt.contains("delegated Bonsai subagent"));
            assert!(prompt.contains("TRUSTED_ROOT_STEERING"));
            for unavailable in [
                "todowrite",
                "set_session_title",
                "websearch",
                "## Repository map",
            ] {
                assert!(!prompt.contains(unavailable), "{unavailable}");
            }
            if self.expected_tools == ["read"] {
                assert!(!prompt.contains("## Skills"));
                return Ok(StreamedResponse {
                    content: "Read-only task completed.".to_string(),
                    ..StreamedResponse::default()
                });
            }
            assert!(prompt.contains("## Skills"));
            assert!(prompt.contains("trace-code — Trace code"));

            if !self.called.swap(true, std::sync::atomic::Ordering::Relaxed) {
                return Ok(StreamedResponse {
                    tool_calls: vec![crate::provider::ToolCall {
                        id: "load-trace-code".to_string(),
                        name: "skill".to_string(),
                        arguments: r#"{"name":"trace-code"}"#.to_string(),
                    }],
                    ..StreamedResponse::default()
                });
            }

            assert!(messages.iter().any(|message| matches!(
                message,
                ChatCompletionRequestMessage::System(system)
                    if format!("{:?}", system.content).contains("LOADED_PROJECT_SKILL_BODY")
            )));
            Ok(StreamedResponse {
                content: "Loaded trace-code.".to_string(),
                ..StreamedResponse::default()
            })
        }
    }

    let project = tempfile::TempDir::new().unwrap();
    let root = project.path().canonicalize().unwrap();
    std::fs::write(root.join("AGENTS.md"), "TRUSTED_ROOT_STEERING").unwrap();
    let skill_dir = root.join(".bonsai/skills/trace-code");
    std::fs::create_dir_all(&skill_dir).unwrap();
    std::fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: trace-code\ndescription: Trace code\n---\nLOADED_PROJECT_SKILL_BODY",
    )
    .unwrap();
    let skills = crate::resource::skill::shared_registry(
        crate::resource::skill::SkillRegistry::load_from(&root, &root.join("home")),
    );
    let factory: SubagentProviderFactory = Arc::new(|name, _| {
        Box::pin(async move {
            let expected_tools = if name == "no-skill" {
                vec!["read"]
            } else {
                vec!["read", "skill"]
            };
            SubagentProviderConfig::new(
                Box::new(SkillProvider {
                    expected_tools,
                    called: Default::default(),
                }),
                DEFAULT_CONTEXT_WINDOW_TOKENS as usize,
                PromptEstimator::heuristic(),
                "test-model".to_string(),
            )
        })
    });
    let mut registry = ToolRegistry::new();
    registry.register(Arc::new(DummyTool("read")));
    registry.register(Arc::new(crate::tool::skill::SkillTool::new(skills.clone())));
    let registry = Arc::new(registry);
    let runner = SubagentRunner::new(
        factory,
        registry.clone(),
        registry,
        ReadTracker::new(),
        Arc::new(ProjectInfoRuntime::new(None)),
        Arc::new(SubagentRegistry::new()),
        root,
    )
    .skills(skills);
    let custom = custom_registry(&[
        (
            "scoped",
            "---\nname: scoped\ndescription: Inspect\ntools: [read, skill]\n---\nInspect.",
        ),
        (
            "unscoped",
            "---\nname: unscoped\ndescription: Inspect\n---\nInspect.",
        ),
        (
            "no-skill",
            "---\nname: no-skill\ndescription: Inspect\ntools: [read]\n---\nInspect.",
        ),
    ]);
    let tool = AgentTool::new(runner, crate::resource::agent::shared_registry(custom));
    for (name, expected) in [
        ("explore", "Loaded trace-code."),
        ("scoped", "Loaded trace-code."),
        ("unscoped", "Loaded trace-code."),
        ("no-skill", "Read-only task completed."),
    ] {
        let output = tool
            .execute(serde_json::json!({ "agent": name, "prompt": "Inspect the project." }))
            .await
            .unwrap();
        let ToolOutput::TextWithUsage { text, .. } = output else {
            panic!("expected a delegated conclusion");
        };
        assert_eq!(text, expected, "{name}");
    }
}

#[tokio::test]
async fn delegated_agent_inherits_restricted_workspace_steering_boundary() {
    struct CaptureProvider(Arc<std::sync::Mutex<Vec<String>>>);
    #[async_trait]
    impl crate::provider::test_utils::ScriptedProvider for CaptureProvider {
        async fn stream(
            &self,
            messages: &[ChatCompletionRequestMessage],
            _tools: &[ChatCompletionTool],
            _cancellation: CancellationToken,
            _sink: SharedSink,
        ) -> crate::provider::ProviderResult<StreamedResponse> {
            self.0.lock().unwrap().push(format!("{messages:?}"));
            Ok(StreamedResponse {
                content: "Inspection complete.".to_string(),
                ..StreamedResponse::default()
            })
        }
    }

    let project = tempfile::TempDir::new().unwrap();
    std::fs::create_dir_all(project.path().join("nested")).unwrap();
    std::fs::write(project.path().join("nested/file.rs"), "fn entry() {}\n").unwrap();
    std::fs::write(
        project.path().join("nested/AGENTS.md"),
        "SCOPED_TRUST_BOUNDARY_MARKER",
    )
    .unwrap();
    let project_root = project.path().canonicalize().unwrap();

    for (runtime, trusted) in [
        (ProjectInfoRuntime::new(None), true),
        (ProjectInfoRuntime::restricted(None), false),
    ] {
        let captured = Arc::new(std::sync::Mutex::new(Vec::new()));
        let factory: SubagentProviderFactory = {
            let captured = captured.clone();
            Arc::new(move |_, _| {
                let provider = CaptureProvider(captured.clone());
                Box::pin(async move {
                    SubagentProviderConfig::new(
                        Box::new(provider),
                        DEFAULT_CONTEXT_WINDOW_TOKENS as usize,
                        PromptEstimator::heuristic(),
                        "test-model".to_string(),
                    )
                })
            })
        };
        let runner = SubagentRunner::new(
            factory,
            empty_sub_registry(),
            empty_sub_registry(),
            ReadTracker::new(),
            Arc::new(runtime),
            Arc::new(SubagentRegistry::new()),
            project_root.clone(),
        );
        let (result, _, _, _) = runner
            .run_new(
                test_run_spec(
                    "explore",
                    "Inspect the project.",
                    "Inspect @nested/file.rs",
                    empty_sub_registry(),
                    BuiltinSubagentBudget::Explore.limits(),
                ),
                CancellationToken::new(),
            )
            .await;
        assert!(result.is_ok(), "{result:?}");
        let requests = captured.lock().unwrap();
        assert!(!requests.is_empty());
        assert_eq!(
            requests.join("\n").contains("SCOPED_TRUST_BOUNDARY_MARKER"),
            trusted
        );
    }
}

#[tokio::test]
async fn explore_returns_subagent_conclusion() {
    let tool = agent_tool();
    let result = tool
        .execute(serde_json::json!({ "agent": "explore", "prompt": "where is main" }))
        .await
        .unwrap();
    let ToolOutput::TextWithUsage {
        text,
        usage,
        usage_turns,
        workspace_effect,
        ..
    } = result
    else {
        panic!("agent tool should return text with usage");
    };
    assert_eq!(text, "Found it at src/lib.rs:1.");
    assert_eq!(usage.prompt_tokens, 11);
    assert_eq!(usage.completion_tokens, 7);
    assert_eq!(usage_turns.len(), 1);
    assert_eq!(usage_turns[0].lane_kind, ExecutionLaneKind::Subagent);
    assert_eq!(usage_turns[0].lane_id, "sub-1");
    assert_eq!(usage_turns[0].lane_seq, 1);
    assert_eq!(usage_turns[0].provider_id.as_deref(), Some("test-provider"));
    assert_eq!(usage_turns[0].model.as_deref(), Some("test-model"));
    assert_eq!(
        workspace_effect,
        crate::tool::ToolWorkspaceEffect::NoMutation
    );
}

#[tokio::test]
async fn out_of_root_delegation_fails_before_starting_subagent() {
    let project = tempfile::TempDir::new().unwrap();
    let outside = tempfile::TempDir::new().unwrap();
    let runner = SubagentRunner::new(
        factory(),
        empty_sub_registry(),
        empty_sub_registry(),
        ReadTracker::new(),
        Arc::new(ProjectInfoRuntime::new(None)),
        Arc::new(SubagentRegistry::new()),
        project.path().to_path_buf(),
    );
    let tool = AgentTool::new(
        runner,
        crate::resource::agent::shared_registry(Arc::new(AgentRegistry::empty())),
    );

    let error = tool
        .execute(serde_json::json!({
            "agent": "explore",
            "prompt": format!("inspect `{}:9`", outside.path().display()),
        }))
        .await
        .expect_err("out-of-root delegation must fail before launch");

    let message = error.to_string();
    assert!(
        message.contains("outside the current project root"),
        "{message}"
    );
    assert!(
        message.contains("Launch Bonsai from that project"),
        "{message}"
    );
    assert!(tool.runner.subagents().list().is_empty());
}

#[test]
fn path_preflight_allows_existing_paths_inside_project() {
    let project = tempfile::TempDir::new().unwrap();
    let source = project.path().join("src/main.rs");
    std::fs::create_dir_all(source.parent().unwrap()).unwrap();
    std::fs::write(&source, "fn main() {}\n").unwrap();

    let prompt = format!("inspect `{}:12:4`", source.display());
    assert_eq!(
        outside_project_path_in_prompt(&prompt, project.path()),
        None
    );
}

#[test]
fn root_slash_is_not_flagged() {
    let project = tempfile::TempDir::new().unwrap();
    let prompt = "look at / for the filesystem root";
    assert_eq!(outside_project_path_in_prompt(prompt, project.path()), None);
}

#[test]
fn top_level_users_is_not_flagged() {
    let project = tempfile::TempDir::new().unwrap();
    let prompt = "check /Users directory";
    assert_eq!(outside_project_path_in_prompt(prompt, project.path()), None);
}

#[cfg(unix)]
#[test]
fn outside_path_still_rejected() {
    let project = tempfile::TempDir::new().unwrap();
    let prompt = "read /etc/passwd";
    let matched = outside_project_path_in_prompt(prompt, project.path());
    assert!(matched.is_some(), "must reject outside path /etc/passwd");
}

#[cfg(unix)]
#[test]
fn source_location_outside_still_rejected() {
    let project = tempfile::TempDir::new().unwrap();
    let prompt = "inspect `/etc/hosts:1:5`";
    let matched = outside_project_path_in_prompt(prompt, project.path());
    assert!(matched.is_some(), "must reject outside path /etc/hosts");
}

#[cfg(windows)]
#[test]
fn a_path_on_a_drive_is_rejected_outside_the_project() {
    let project = tempfile::TempDir::new().unwrap();
    let outside = tempfile::NamedTempFile::new().unwrap();
    for location in ["", ":1:5"] {
        let prompt = format!("inspect `{}{location}`", outside.path().display());
        assert!(
            outside_project_path_in_prompt(&prompt, project.path()).is_some(),
            "{prompt}"
        );
    }
}

#[tokio::test]
async fn read_only_agent_can_run_in_background() {
    let tool =
        agent_tool_with_background_wake(empty_sub_registry(), Arc::new(AgentRegistry::empty()));
    let result = tool
        .execute(serde_json::json!({
            "agent": "explore",
            "prompt": "where is main",
            "run_in_background": true
        }))
        .await
        .unwrap();

    let ToolOutput::SubagentStarted {
        subtask_id,
        message,
    } = result
    else {
        panic!("expected background subagent start");
    };
    assert!(message.contains(&subtask_id));
    tool.runner
        .subagents()
        .attach_tool_call(&subtask_id, "call-1")
        .expect("background completion should be attached to its parent tool call");

    tokio::time::timeout(Duration::from_secs(1), async {
        loop {
            if tool
                .runner
                .subagents()
                .snapshot(&subtask_id)
                .is_some_and(|snapshot| snapshot.status.is_finished())
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let completed = tool.runner.subagents().drain_completed_for_agent();
    assert_eq!(completed.len(), 1);
    assert_eq!(completed[0].snapshot.id.as_ref(), subtask_id);
    assert_eq!(completed[0].usage_turns[0].lane_id, subtask_id);
    assert_eq!(
        completed[0].usage_turns[0].parent_tool_call_id.as_deref(),
        Some("call-1")
    );
    assert_eq!(
        completed[0].snapshot.result.as_deref(),
        Some("Found it at src/lib.rs:1.")
    );
}

#[tokio::test]
async fn session_spend_caps_reject_background_agent_launch() {
    use crate::run_budget::ChildBudget;
    for (budget, reason) in [
        (
            ChildBudget {
                billed_tokens: Some(100),
                ..Default::default()
            },
            "cumulative billed-token hard limit",
        ),
        (
            ChildBudget {
                cost_micros: Some(100),
                ..Default::default()
            },
            "session cost limit",
        ),
        (
            ChildBudget {
                incomplete: true,
                ..Default::default()
            },
            "incomplete budget accounting",
        ),
    ] {
        let tool =
            agent_tool_with_background_wake(empty_sub_registry(), Arc::new(AgentRegistry::empty()));
        let context = crate::tool::ToolExecutionContext::new(
            "call-1".to_string(),
            Arc::new(crate::output::StdoutSink),
        )
        .with_child_budget(budget);
        let error = tool
            .execute_with_context(
                serde_json::json!({
                    "agent": "explore",
                    "prompt": "where is main",
                    "run_in_background": true
                }),
                context,
            )
            .await
            .unwrap_err()
            .to_string();

        assert!(error.contains(reason));
        assert!(tool.runner.subagents().list().is_empty());
    }
}
#[tokio::test]
async fn background_without_wake_loop_runs_synchronously() {
    #[derive(Default)]
    struct StatusSink(std::sync::Mutex<Vec<String>>);
    impl crate::output::OutputSink for StatusSink {
        fn status(&self, text: &str) {
            self.0.lock().unwrap().push(text.to_string());
        }
    }
    let tool = agent_tool();
    let sink = Arc::new(StatusSink::default());
    let result = tool
        .execute_with_context(
            serde_json::json!({
                "agent": "explore",
                "prompt": "where is main",
                "run_in_background": true
            }),
            crate::tool::ToolExecutionContext::new("call-1".to_string(), sink.clone()),
        )
        .await
        .unwrap();

    let ToolOutput::TextWithUsage {
        text,
        usage,
        usage_turns,
        ..
    } = result
    else {
        panic!("agent tool should fall back to synchronous execution");
    };
    assert_eq!(text, "Found it at src/lib.rs:1.");
    assert_eq!(usage.prompt_tokens, 11);
    assert_eq!(usage.completion_tokens, 7);
    assert_eq!(usage_turns.len(), 1);
    assert!(
        sink.0
            .lock()
            .unwrap()
            .iter()
            .any(|status| status.contains("running synchronously"))
    );

    let runs = tool.runner.subagents().list();
    assert_eq!(runs.len(), 1);
    assert!(!runs[0].detached);
    assert!(
        tool.runner
            .subagents()
            .drain_completed_for_agent()
            .is_empty()
    );
}

#[tokio::test]
async fn mutating_agent_cannot_run_in_background() {
    let custom = custom_registry(&[(
        "fixer",
        "---\nname: fixer\ndescription: d\ntools: [bash]\n---\nprompt",
    )]);
    let runner = test_runner_with_full_registry(
        sub_registry_with(&["read"]),
        sub_registry_with(&["read", "bash"]),
    )
    .with_background_wake();
    let tool = AgentTool::new(runner, crate::resource::agent::shared_registry(custom));

    let err = tool
        .execute(serde_json::json!({
            "agent": "fixer",
            "prompt": "change it",
            "run_in_background": true
        }))
        .await
        .unwrap_err()
        .to_string();

    assert!(err.contains("run_in_background is only supported for read-only subagents"));
}

#[tokio::test]
async fn terminal_agent_cannot_be_detached() {
    let custom = custom_registry(&[(
        "shell",
        "---\nname: shell\ndescription: d\ntools: [terminal]\n---\nprompt",
    )]);
    let runner = test_runner_with_full_registry(
        sub_registry_with(&["read"]),
        sub_registry_with(&["read", "terminal", "question"]),
    )
    .with_background_wake();
    let tool = AgentTool::new(runner, crate::resource::agent::shared_registry(custom));
    let error = tool
        .execute(serde_json::json!({"agent":"shell","prompt":"work","run_in_background":true}))
        .await
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("only supported for read-only subagents"),
        "{error}"
    );
    assert!(tool.runner.subagents().list().is_empty());
}

#[tokio::test]
async fn question_only_agent_can_still_run_in_background() {
    let custom = custom_registry(&[(
        "asker",
        "---\nname: asker\ndescription: d\ntools: [question]\n---\nprompt",
    )]);
    let runner = test_runner_with_full_registry(
        sub_registry_with(&["read"]),
        sub_registry_with(&["read", "question"]),
    )
    .with_background_wake();
    let tool = AgentTool::new(runner, crate::resource::agent::shared_registry(custom));
    let output = tool
        .execute(serde_json::json!({
            "agent":"asker", "prompt":"ask for clarification", "run_in_background":true
        }))
        .await
        .unwrap();
    let ToolOutput::SubagentStarted { subtask_id, .. } = output else {
        panic!("expected a background child");
    };
    tokio::time::timeout(Duration::from_secs(1), async {
        loop {
            if tool
                .runner
                .subagents()
                .snapshot(&subtask_id)
                .is_some_and(|snapshot| snapshot.status.is_finished())
            {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn dropping_subagent_run_cancels_provider_token() {
    let started = Arc::new(tokio::sync::Notify::new());
    let cancelled = Arc::new(tokio::sync::Notify::new());
    let factory: SubagentProviderFactory = {
        let started = started.clone();
        let cancelled = cancelled.clone();
        Arc::new(move |_agent: String, _chain: SubagentModelChain| {
            let started = started.clone();
            let cancelled = cancelled.clone();
            Box::pin(async move {
                SubagentProviderConfig::new(
                    Box::new(SpawnedCancellationProvider { started, cancelled }),
                    DEFAULT_CONTEXT_WINDOW_TOKENS as usize,
                    PromptEstimator::heuristic(),
                    "test-model".to_string(),
                )
            })
        })
    };
    let runner = SubagentRunner::new(
        factory,
        empty_sub_registry(),
        empty_sub_registry(),
        ReadTracker::new(),
        Arc::new(ProjectInfoRuntime::new(None)),
        Arc::new(SubagentRegistry::new()),
        std::env::temp_dir(),
    );
    let handle = tokio::spawn(async move {
        runner
            .run_new(
                test_run_spec(
                    "explore",
                    "read only",
                    "wait",
                    empty_sub_registry(),
                    BuiltinSubagentBudget::Explore.limits(),
                ),
                CancellationToken::new(),
            )
            .await
    });

    tokio::time::timeout(Duration::from_secs(1), started.notified())
        .await
        .expect("provider should start");
    handle.abort();
    let _ = handle.await;
    tokio::time::timeout(Duration::from_secs(1), cancelled.notified())
        .await
        .expect("dropping the subagent run must cancel its provider token");
}

#[tokio::test]
async fn cancel_all_running_cancels_provider_and_subtask_record() {
    let started = Arc::new(tokio::sync::Notify::new());
    let cancelled = Arc::new(tokio::sync::Notify::new());
    let factory: SubagentProviderFactory = {
        let started = started.clone();
        let cancelled = cancelled.clone();
        Arc::new(move |_agent: String, _chain: SubagentModelChain| {
            let started = started.clone();
            let cancelled = cancelled.clone();
            Box::pin(async move {
                SubagentProviderConfig::new(
                    Box::new(CancellableProvider { started, cancelled }),
                    DEFAULT_CONTEXT_WINDOW_TOKENS as usize,
                    PromptEstimator::heuristic(),
                    "test-model".to_string(),
                )
            })
        })
    };
    let subagents = Arc::new(SubagentRegistry::new());
    let runner = SubagentRunner::new(
        factory,
        empty_sub_registry(),
        empty_sub_registry(),
        ReadTracker::new(),
        Arc::new(ProjectInfoRuntime::new(None)),
        subagents.clone(),
        std::env::temp_dir(),
    );
    let runner_for_task = runner.clone();
    let handle = tokio::spawn(async move {
        runner_for_task
            .run_new(
                test_run_spec(
                    "explore",
                    "read only",
                    "wait",
                    empty_sub_registry(),
                    BuiltinSubagentBudget::Explore.limits(),
                ),
                CancellationToken::new(),
            )
            .await
    });

    tokio::time::timeout(Duration::from_secs(1), started.notified())
        .await
        .expect("provider should start");
    let snap = subagents
        .list()
        .into_iter()
        .next()
        .expect("subtask should be registered");
    assert_eq!(snap.status, SubagentStatus::Running);

    assert_eq!(runner.cancel_all_running(), 1);
    tokio::time::timeout(Duration::from_secs(1), cancelled.notified())
        .await
        .expect("runner cancellation must reach provider token");

    let (result, _usage, _turns, _evidence) = tokio::time::timeout(Duration::from_secs(1), handle)
        .await
        .expect("cancelled subagent should finish promptly")
        .expect("subagent task should not panic");
    let err = result.expect_err("cancelled subagent should return an error");
    assert!(err.to_string().contains("cancelled"), "{err:#}");
    assert_eq!(
        subagents.snapshot(&snap.id).unwrap().status,
        SubagentStatus::Cancelled
    );
    assert_eq!(runner.cancel_all_running(), 0);
}

#[tokio::test]
async fn cancel_all_running_reaches_background_subagents() {
    // A `run_in_background` subagent is detached, but a user cancel must still
    // stop it — regression for background runs surviving cancellation because
    // they were never tracked in `active_runs`.
    let started = Arc::new(tokio::sync::Notify::new());
    let cancelled = Arc::new(tokio::sync::Notify::new());
    let factory: SubagentProviderFactory = {
        let started = started.clone();
        let cancelled = cancelled.clone();
        Arc::new(move |_agent: String, _chain: SubagentModelChain| {
            let started = started.clone();
            let cancelled = cancelled.clone();
            Box::pin(async move {
                SubagentProviderConfig::new(
                    Box::new(CancellableProvider { started, cancelled }),
                    DEFAULT_CONTEXT_WINDOW_TOKENS as usize,
                    PromptEstimator::heuristic(),
                    "test-model".to_string(),
                )
            })
        })
    };
    let subagents = Arc::new(SubagentRegistry::new());
    let runner = SubagentRunner::new(
        factory,
        empty_sub_registry(),
        empty_sub_registry(),
        ReadTracker::new(),
        Arc::new(ProjectInfoRuntime::new(None)),
        subagents.clone(),
        std::env::temp_dir(),
    );

    let subtask_id = runner.run_in_background(
        test_run_spec(
            "explore",
            "read only",
            "wait",
            empty_sub_registry(),
            BuiltinSubagentBudget::Explore.limits(),
        ),
        None,
    );

    // Cancellation must see the run immediately, even before the spawned
    // future gets its first poll and starts the provider.
    assert_eq!(runner.cancel_all_running(), 1);
    assert_eq!(
        subagents.snapshot(&subtask_id).unwrap().status,
        SubagentStatus::Cancelled
    );
    tokio::task::yield_now().await;
    assert!(
        tokio::time::timeout(Duration::from_millis(20), started.notified())
            .await
            .is_err(),
        "a run cancelled before its first poll must not start the provider"
    );
    assert!(
        tokio::time::timeout(Duration::from_millis(20), cancelled.notified())
            .await
            .is_err(),
        "an unstarted provider has no cancellation callback"
    );
}

#[tokio::test]
async fn explore_iteration_budget_gets_one_tool_disabled_conclude_turn() {
    use std::sync::atomic::Ordering;

    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let saw_conclude = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let saw_tools_disabled = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let factory: SubagentProviderFactory = {
        let calls = calls.clone();
        let saw_conclude = saw_conclude.clone();
        let saw_tools_disabled = saw_tools_disabled.clone();
        Arc::new(move |_agent, _override| {
            let provider = ConcludeAfterBudgetProvider {
                calls: calls.clone(),
                saw_conclude: saw_conclude.clone(),
                saw_tools_disabled: saw_tools_disabled.clone(),
                max_iterations: EXPLORE_MAX_ITERATIONS,
            };
            Box::pin(async move {
                SubagentProviderConfig::new(
                    Box::new(provider),
                    DEFAULT_CONTEXT_WINDOW_TOKENS as usize,
                    PromptEstimator::heuristic(),
                    "test-model".to_string(),
                )
            })
        })
    };
    let runner = SubagentRunner::new(
        factory,
        sub_registry_with(&["read"]),
        sub_registry_with(&["read"]),
        ReadTracker::new(),
        Arc::new(ProjectInfoRuntime::new(None)),
        Arc::new(SubagentRegistry::new()),
        std::env::temp_dir(),
    );

    let (result, _, _, _) = runner
        .run_new(
            test_run_spec(
                "explore",
                "explore",
                "task",
                sub_registry_with(&["read"]),
                BuiltinSubagentBudget::Explore.limits(),
            ),
            CancellationToken::new(),
        )
        .await;

    let conclusion = result.expect("conclude turn should return a review conclusion");
    assert_eq!(conclusion, "Major: src/lib.rs:1 is incorrect.");
    assert_eq!(calls.load(Ordering::SeqCst), EXPLORE_MAX_ITERATIONS + 1);
    assert!(saw_conclude.load(Ordering::SeqCst));
    assert!(saw_tools_disabled.load(Ordering::SeqCst));
}

#[tokio::test]
async fn self_review_timeout_gets_one_bounded_conclude_turn() {
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let factory: SubagentProviderFactory = {
        let calls = calls.clone();
        Arc::new(move |_agent, _override| {
            let provider = ConcludeAfterTimeoutProvider {
                calls: calls.clone(),
            };
            Box::pin(async move {
                SubagentProviderConfig::new(
                    Box::new(provider),
                    DEFAULT_CONTEXT_WINDOW_TOKENS as usize,
                    PromptEstimator::heuristic(),
                    "test-model".to_string(),
                )
            })
        })
    };
    let runner = SubagentRunner::new(
        factory,
        empty_sub_registry(),
        empty_sub_registry(),
        ReadTracker::new(),
        Arc::new(ProjectInfoRuntime::new(None)),
        Arc::new(SubagentRegistry::new()),
        std::env::temp_dir(),
    );
    let result = runner
        .run_new(
            SubagentRunSpec {
                batch_task: None,
                label: "self-review-timeout-test".to_string(),
                instructions: "review".to_string(),
                task: "task".to_string(),
                registry: empty_sub_registry(),
                unresolved_grant: None,
                model_chain: SubagentModelChain::default(),
                lane_kind: ExecutionLaneKind::SelfReview,
                limits: SubagentRunLimits {
                    max_iterations: 8,
                    timeout: Duration::from_millis(10),
                    conclude_timeout: Duration::from_secs(1),
                },
            },
            CancellationToken::new(),
        )
        .await
        .0;

    assert_eq!(result.unwrap_or_default(), "The changes look correct.");
    assert_eq!(
        calls.load(std::sync::atomic::Ordering::SeqCst),
        2,
        "one timed-out attempt plus one conclude turn"
    );
}

#[tokio::test]
async fn conclude_timeout_returns_bounded_partial_evidence() {
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let factory: SubagentProviderFactory = {
        let calls = calls.clone();
        Arc::new(move |_agent, _override| {
            let provider = NeverConcludeProvider {
                calls: calls.clone(),
            };
            Box::pin(async move {
                SubagentProviderConfig::new(
                    Box::new(provider),
                    DEFAULT_CONTEXT_WINDOW_TOKENS as usize,
                    PromptEstimator::heuristic(),
                    "test-model".to_string(),
                )
            })
        })
    };
    let registry = Arc::new(SubagentRegistry::new());
    let runner = SubagentRunner::new(
        factory,
        empty_sub_registry(),
        empty_sub_registry(),
        ReadTracker::new(),
        Arc::new(ProjectInfoRuntime::new(None)),
        registry.clone(),
        std::env::temp_dir(),
    );
    let result = runner
        .run_new(
            SubagentRunSpec {
                batch_task: None,
                label: "partial-timeout-test".to_string(),
                instructions: "explore".to_string(),
                task: "task".to_string(),
                registry: empty_sub_registry(),
                unresolved_grant: None,
                model_chain: SubagentModelChain::default(),
                lane_kind: ExecutionLaneKind::Subagent,
                limits: SubagentRunLimits {
                    max_iterations: 8,
                    timeout: Duration::from_millis(250),
                    conclude_timeout: Duration::from_millis(250),
                },
            },
            CancellationToken::new(),
        )
        .await
        .0;

    let error = result.expect_err("both provider calls should time out");
    let message = format!("{error:#}");
    assert!(message.contains("Partial subagent evidence"), "{message}");
    assert!(message.contains("src/lib.rs:9"), "{message}");
    assert!(
        message.contains("<<<untrusted-content source=\"subagent:partial\">>>"),
        "{message}"
    );
    let snapshot = registry.list().into_iter().next().unwrap();
    assert_eq!(snapshot.status, SubagentStatus::TimedOut);
    assert!(
        snapshot
            .result
            .as_deref()
            .is_some_and(|result| result.contains("src/lib.rs:9"))
    );
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 3);
}

#[tokio::test]
async fn scoped_project_info_runtime_is_per_subagent_run() {
    let custom = custom_registry(&[
        (
            "reader",
            "---\nname: reader\ndescription: d\ntools: [project_info, read]\n---\nprompt",
        ),
        (
            "searcher",
            "---\nname: searcher\ndescription: d\ntools: [project_info, grep]\n---\nprompt",
        ),
    ]);
    let project_root = tempfile::TempDir::new().unwrap();
    let base_runtime = Arc::new(ProjectInfoRuntime::new(None));
    let mut sub_registry = ToolRegistry::new();
    sub_registry.register(Arc::new(crate::tool::ProjectInfoTool::new(
        project_root.path().to_path_buf(),
        base_runtime,
    )));
    sub_registry.register(Arc::new(DummyTool("read")));
    sub_registry.register(Arc::new(DummyTool("grep")));
    let tool = agent_tool_with(Arc::new(sub_registry), custom);

    let reader = tool.resolve("reader").unwrap();
    let searcher = tool.resolve("searcher").unwrap();
    let (reader_registry, reader_runtime) = tool
        .runner
        .registry_for_run(&reader.registry, ReadTracker::new())
        .unwrap();
    let (searcher_registry, searcher_runtime) = tool
        .runner
        .registry_for_run(&searcher.registry, ReadTracker::new())
        .unwrap();

    reader_runtime.set_active_tools("coding", reader_registry.names().collect());
    searcher_runtime.set_active_tools("coding", searcher_registry.names().collect());

    assert_eq!(
        project_info_tools(&reader_registry).await,
        vec!["project_info".to_string(), "read".to_string()]
    );
    assert_eq!(
        project_info_tools(&searcher_registry).await,
        vec!["project_info".to_string(), "grep".to_string()]
    );
}

#[tokio::test]
async fn subagent_run_registries_do_not_share_read_evidence() {
    use crate::storage::test_utils::TestStorage;
    use crate::tool::registry_assembly::{ToolRegistryDeps, build_tool_registries, tests::fixture};

    fn child_runner(db: &TestStorage) -> SubagentRunner {
        let (_, _, _, runner) = build_tool_registries(ToolRegistryDeps {
            subagent_provider_factory: Some(factory()),
            yolo_mode: crate::yolo::YoloMode::with_level(crate::tool::ApprovalLevel::Balanced),
            ..fixture(db)
        });
        runner.unwrap()
    }
    let db = TestStorage::new().await;
    tokio::fs::write(db.project_path().join("data.txt"), "one\n")
        .await
        .unwrap();
    let runner = child_runner(&db);
    let (first_registry, _) = runner
        .registry_for_run(runner.full_registry(), ReadTracker::new())
        .unwrap();
    let read = first_registry.get("read").unwrap();
    read.execute(serde_json::json!({ "path": "data.txt" }))
        .await
        .unwrap();
    assert_eq!(
        first_registry.names().collect::<Vec<_>>(),
        runner.full_registry().names().collect::<Vec<_>>()
    );
    let missing = serde_json::json!({"path":"missing.md"});
    assert!(read.execute(missing.clone()).await.is_err());
    assert!(matches!(
        read.execute(missing.clone()).await.unwrap(),
        ToolOutput::MissingPathReuse { .. }
    ));
    let other = TestStorage::new().await;
    tokio::fs::write(other.project_path().join("missing.md"), "other")
        .await
        .unwrap();
    let other_runner = child_runner(&other);
    let (other_registry, _) = other_runner
        .registry_for_run(other_runner.read_only_registry(), ReadTracker::new())
        .unwrap();
    assert!(other_registry.get("write").is_none());
    assert!(matches!(
        other_registry
            .get("read")
            .unwrap()
            .execute(missing.clone())
            .await
            .unwrap(),
        ToolOutput::Read { .. }
    ));
    let write = first_registry.get("write").unwrap();
    write
        .execute(serde_json::json!({ "path": "data.txt", "content": "two\n" }))
        .await
        .unwrap();

    let (second_registry, _) = runner
        .registry_for_run(runner.full_registry(), ReadTracker::new())
        .unwrap();
    let second_read = second_registry.get("read").unwrap();
    assert!(second_read.execute(missing.clone()).await.is_err());
    tokio::fs::write(db.project_path().join("missing.md"), "new")
        .await
        .unwrap();
    assert!(matches!(
        read.execute(missing).await.unwrap(),
        ToolOutput::Read { .. }
    ));
    let write = second_registry.get("write").unwrap();
    let err = write
        .execute(serde_json::json!({ "path": "data.txt", "content": "three\n" }))
        .await
        .unwrap_err()
        .to_string();

    assert!(err.contains("must be read before overwriting"), "{err}");
}

#[test]
fn isolated_registry_cannot_upgrade_a_reader_to_a_writer() {
    let source = sub_registry_with(&["read"]);
    let runner = SubagentRunner::new_with_registry_factory(
        factory(),
        source.clone(),
        sub_registry_with(&["write"]),
        Arc::new(|_, _, _| Ok(sub_registry_with(&["read", "write"]))),
        Arc::new(ProjectInfoRuntime::new(None)),
        Arc::new(SubagentRegistry::new()),
        std::env::temp_dir(),
    );
    let error = runner
        .registry_for_run(&source, ReadTracker::new())
        .err()
        .unwrap();
    assert!(error.to_string().contains("gained effects"));
}

#[tokio::test]
async fn concurrent_dispatches_cannot_admit_another_child_alongside_a_writer() {
    // Exercise the runner directly, without the parent batcher's ordering.
    let (started, mut admissions) = tokio::sync::mpsc::unbounded_channel();
    let runner = SubagentRunner::new(
        Arc::new(move |name, _| {
            started.send(name).unwrap();
            Box::pin(std::future::pending())
        }),
        empty_sub_registry(),
        sub_registry_with(&["write"]),
        ReadTracker::new(),
        Arc::new(ProjectInfoRuntime::new(None)),
        Arc::new(SubagentRegistry::new()),
        std::env::temp_dir(),
    );
    let custom = custom_registry(&[
        (
            "fixer",
            "---\nname: fixer\ndescription: d\ntools: [write]\n---\nprompt",
        ),
        (
            "unresolved",
            "---\nname: unresolved\ndescription: d\ntools: [missing_tool]\n---\nprompt",
        ),
    ]);
    let tool = AgentTool::new(
        runner.clone(),
        crate::resource::agent::shared_registry(custom),
    );
    let launch = |name| Box::pin(tool.execute(serde_json::json!({"agent":name,"prompt":"work"})));
    for target in ["fixer", "unresolved"] {
        let mut reader = launch("explore");
        let mut writer = launch(target);
        let mut other_writer = launch("fixer");
        let mut last = launch("review");
        assert!(futures::poll!(&mut reader).is_pending());
        assert_eq!(admissions.try_recv().unwrap(), "explore");
        assert!(futures::poll!(&mut writer).is_pending());
        assert!(admissions.is_empty());
        drop(reader);
        assert!(futures::poll!(&mut writer).is_pending());
        assert_eq!(admissions.try_recv().unwrap(), target);
        assert!(futures::poll!(&mut other_writer).is_pending());
        assert!(futures::poll!(&mut last).is_pending());
        assert!(admissions.is_empty());
        drop(other_writer);
        drop(writer);
        assert!(futures::poll!(&mut last).is_pending());
        assert_eq!(admissions.try_recv().unwrap(), "review");
        drop(last);
        assert!(!runner.has_active_runs());
    }
}
