use super::*;

fn planner_registry(fixture: &TestFixture) -> Arc<ToolRegistry> {
    let mut registry = ToolRegistry::new();
    registry.register(Arc::new(crate::tool::ReadTool::new(
        fixture.project_root.clone(),
        fixture.read_tracker.clone(),
    )));
    registry.register(Arc::new(crate::tool::ReadRegionTool::new(
        fixture.project_root.clone(),
        fixture.read_tracker.clone(),
    )));
    registry.register(Arc::new(MockTool::new("plan_replace_draft", "ok")));
    registry.register(Arc::new(MockTool::new("plan_tasks", "ok")));
    Arc::new(registry)
}

#[tokio::test]
async fn batch_setup_can_read_files_in_one_turn_with_separate_evidence() {
    let fixture = TestFixture::new();
    let left = fixture.create_file("src/left.rs", "const LEFT_BOUNDARY: bool = true;");
    let right = fixture.create_file("src/right.rs", "const RIGHT_BOUNDARY: bool = true;");
    let untouched = fixture.create_file("src/private.rs", "PRIVATE_MARKER_NOT_REQUESTED");
    let done = || {
        Ok(StreamedResponse {
            content: "Review the plan.".into(),
            ..StreamedResponse::default()
        })
    };
    let provider = MockProvider::new(vec![
        Ok(StreamedResponse {
            tool_calls: vec![test_tool_call(
                "inspect",
                "read_files",
                r#"{"paths":["src/left.rs","missing.rs","src/right.rs"]}"#,
            )],
            ..StreamedResponse::default()
        }),
        done(),
        done(),
    ]);
    let names = provider.tool_names();
    let requests = provider.requests();
    let mut agent = Agent::new(
        Box::new(provider),
        empty_registry(),
        planner_registry(&fixture),
        fixture.read_tracker.clone(),
        String::new(),
        fixture.project_root.clone(),
    )
    .unwrap();
    agent.set_mode(AgentMode::Planning);
    for prompt in [
        crate::plan::split_goal_prompt("Compare left and right"),
        "Review the plan".into(),
    ] {
        agent
            .run(&prompt, CancellationToken::new(), Arc::new(StdoutSink))
            .await
            .unwrap();
    }
    let names = names.lock().await;
    assert!(
        names[0].iter().any(|name| name == "read_files"),
        "{:?}",
        names[0]
    );
    assert!(!names[2].iter().any(|name| name == "read_files"));
    let requests = requests.lock().await;
    let follow_up = serde_json::to_value(&requests[1]).unwrap();
    let text = follow_up.to_string();
    assert!(text.contains("LEFT_BOUNDARY") && text.contains("RIGHT_BOUNDARY"));
    assert!(text.contains("missing.rs") && !text.contains("PRIVATE_MARKER_NOT_REQUESTED"));
    for step in [1, 2] {
        let wire = serde_json::to_value(&requests[step]).unwrap();
        let messages = wire.as_array().unwrap();
        let calls = messages
            .iter()
            .find_map(|m| m["tool_calls"].as_array())
            .unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0]["function"]["name"], "read_files");
        let args: serde_json::Value =
            serde_json::from_str(calls[0]["function"]["arguments"].as_str().unwrap()).unwrap();
        assert_eq!(
            args["paths"],
            serde_json::json!(["src/left.rs", "missing.rs", "src/right.rs"])
        );
        let answers = messages
            .iter()
            .filter(|m| m["role"] == "tool")
            .collect::<Vec<_>>();
        assert_eq!(answers.len(), 1);
        assert_eq!(answers[0]["tool_call_id"], calls[0]["id"]);
        let grouped: serde_json::Value =
            serde_json::from_str(answers[0]["content"].as_str().unwrap()).unwrap();
        assert_eq!(grouped.as_array().unwrap().len(), 3);
        assert_eq!(grouped[0]["path"], "src/left.rs");
        assert_eq!(grouped[1]["path"], "missing.rs");
        assert_eq!(grouped[2]["path"], "src/right.rs");
        assert!(
            grouped[0]["output"]
                .as_str()
                .unwrap()
                .contains("LEFT_BOUNDARY")
        );
        assert!(
            grouped[2]["output"]
                .as_str()
                .unwrap()
                .contains("RIGHT_BOUNDARY")
        );
        for marker in ["LEFT_BOUNDARY", "RIGHT_BOUNDARY", "missing.rs"] {
            assert!(answers[0]["content"].to_string().contains(marker));
        }
    }

    // Internally these are ordinary reads with their own evidence and IDs.
    let saved = serde_json::to_value(&agent.messages).unwrap();
    let messages = saved.as_array().unwrap();
    let reads = messages
        .iter()
        .find_map(|m| m["tool_calls"].as_array())
        .unwrap();
    assert_eq!(reads.len(), 3);
    let mut seen = std::collections::BTreeSet::new();
    for call in reads {
        assert_eq!(call["function"]["name"], "read_region");
        let id = call["id"].as_str().unwrap();
        assert!(seen.insert(id));
        assert_eq!(
            messages.iter().filter(|m| m["tool_call_id"] == id).count(),
            1
        );
    }
    for path in [left, right] {
        assert!(
            fixture
                .read_tracker
                .was_fully_read(&path.canonicalize().unwrap())
                .await
        );
    }
    assert!(
        !fixture
            .read_tracker
            .is_read(&untouched.canonicalize().unwrap())
            .await
    );

    let encoded = serde_json::to_string(&agent.tool_call_identity_snapshot()).unwrap();
    let restored: Vec<crate::provider::ToolCallIdentity> = serde_json::from_str(&encoded).unwrap();
    agent.restore_tool_call_identities(&restored);
    let id = reads[2]["id"].as_str().unwrap();
    let target = crate::context_view::ContextNodeId::tool(id).into_string();
    assert!(agent.apply_context_control_action(&target, ContextControlAction::ToggleStub));
    let projected = serde_json::to_value(agent.outgoing_messages_for(&agent.messages)).unwrap();
    let messages = projected.as_array().unwrap();
    let outputs = messages
        .iter()
        .filter(|message| message["role"] == "tool")
        .collect::<Vec<_>>();
    assert_eq!(outputs.len(), 1);
    let body = outputs[0]["content"].as_str().unwrap();
    assert!(body.contains("LEFT_BOUNDARY") && body.contains("Tool output stubbed"));
    assert!(!body.contains("RIGHT_BOUNDARY"));
}

async fn inspect_fixture(
    fixture: &TestFixture,
    calls: Vec<crate::provider::ToolCall>,
    hook: Option<&str>,
) -> Agent {
    let provider = MockProvider::new(vec![
        Ok(StreamedResponse {
            tool_calls: calls,
            ..Default::default()
        }),
        Ok(StreamedResponse {
            content: "Ready for review.".into(),
            ..Default::default()
        }),
    ]);
    let mut builder = Agent::builder(
        Box::new(provider),
        empty_registry(),
        planner_registry(fixture),
        fixture.read_tracker.clone(),
        fixture.project_root.clone(),
    );
    if let Some(script) = hook {
        builder =
            builder.hooks(super::read_dedup::rewrite_hook(fixture, "read_region", script).await);
    }
    let mut agent = builder.build().unwrap();
    agent.set_mode(AgentMode::Planning);
    agent
        .run(
            &crate::plan::split_goal_prompt("Compare requested files"),
            CancellationToken::new(),
            Arc::new(StdoutSink),
        )
        .await
        .unwrap();
    agent
}

#[tokio::test]
async fn read_files_preserves_partial_coverage_and_never_grants_a_secret_read() {
    let fixture = TestFixture::new();
    let credential = fixture.create_file(".env", "HIDDEN_CREDENTIAL_FIXTURE");
    let large = fixture.create_file(
        "long.rs",
        &("bounded\n".repeat(100) + "DO_NOT_INCLUDE_LINE_101"),
    );
    let small = fixture.create_file("small.rs", "SHORT_FIXTURE");
    let agent = inspect_fixture(
        &fixture,
        vec![test_tool_call(
            "inspect",
            "read_files",
            r#"{"paths":[".env","long.rs","nonexistent.rs","small.rs"]}"#,
        )],
        None,
    )
    .await;
    let projected = serde_json::to_string(&agent.outgoing_messages_for(&agent.messages)).unwrap();
    assert!(
        projected.contains("SHORT_FIXTURE") && projected.contains("100: bounded"),
        "{projected}"
    );
    assert!(projected.contains("credential file") && projected.contains("nonexistent.rs"));
    assert!(!projected.contains("HIDDEN_CREDENTIAL_FIXTURE"));
    assert!(!projected.contains("DO_NOT_INCLUDE_LINE_101"));
    assert!(
        fixture
            .read_tracker
            .was_fully_read(&small.canonicalize().unwrap())
            .await
    );
    assert!(
        !fixture
            .read_tracker
            .was_fully_read(&large.canonicalize().unwrap())
            .await
    );
    assert!(
        !fixture
            .read_tracker
            .is_read(&credential.canonicalize().unwrap())
            .await
    );
}

#[tokio::test]
async fn read_files_honors_each_blocking_hook() {
    let fixture = TestFixture::new();
    let a = fixture.create_file("one.txt", "NEVER_RETURN_FIRST");
    let b = fixture.create_file("two.txt", "NEVER_RETURN_SECOND");
    let agent = inspect_fixture(
        &fixture,
        vec![test_tool_call(
            "inspect",
            "read_files",
            r#"{"paths":["one.txt","two.txt"]}"#,
        )],
        Some(r#"echo '{"decision":"block","reason":"deliberate read veto"}'"#),
    )
    .await;
    let projected = serde_json::to_string(&agent.outgoing_messages_for(&agent.messages)).unwrap();
    assert!(!projected.contains("NEVER_RETURN"));
    assert_eq!(
        projected.matches("deliberate read veto").count(),
        2,
        "{projected}"
    );
    for file in [a, b] {
        assert!(
            !fixture
                .read_tracker
                .is_read(&file.canonicalize().unwrap())
                .await
        );
    }
}

#[tokio::test]
async fn read_files_mixed_calls_cannot_expand() {
    let fixture = TestFixture::new();
    let path = fixture.create_file("one.txt", "NEVER_MIX_MARKER");
    let agent = inspect_fixture(
        &fixture,
        vec![
            test_tool_call(
                "inspect",
                "read_files",
                r#"{"paths":["one.txt","two.txt"]}"#,
            ),
            test_tool_call("also", "plan_tasks", "{}"),
        ],
        None,
    )
    .await;
    let projected = serde_json::to_string(&agent.outgoing_messages_for(&agent.messages)).unwrap();
    assert!(
        projected.contains("read_files alone") && !projected.contains("NEVER_MIX_MARKER"),
        "{projected}"
    );
    assert!(
        !fixture
            .read_tracker
            .is_read(&path.canonicalize().unwrap())
            .await
    );
}

#[tokio::test]
async fn read_files_requires_a_matching_batch_role_and_the_builtin_region_reader() {
    use crate::tool::discovery::{DiscoveryMode, ToolDiscovery};

    let fixture = TestFixture::new();
    let planning = planner_registry(&fixture);
    let writing = Arc::new(planning.filtered(|name| !name.starts_with("plan_")));
    for (mode, registry, wrong_role) in [
        (DiscoveryMode::BatchDraft, &planning, &writing),
        (DiscoveryMode::BatchWriter, &writing, &planning),
    ] {
        let mut discovery = ToolDiscovery::new(mode);
        let (active, advertised) = discovery.project(wrong_role.clone()).unwrap();
        assert!(active.get("read_files").is_none());
        assert!(advertised.get("read_files").is_none());
        if mode == DiscoveryMode::BatchDraft {
            let without = Arc::new(registry.filtered(|name| name != "plan_replace_draft"));
            let (active, advertised) = discovery.project(without).unwrap();
            assert!(active.get("read_files").is_none());
            assert!(advertised.get("read_files").is_none());
        }
        let (active, available) = discovery.project(registry.clone()).unwrap();
        assert!(available.get("read_files").is_some());
        assert!(active.get("read_region").is_some());
        assert!(available.get("read_region").is_none());
        assert!(registry.get("read_files").is_none());

        for missing in ["read", "read_region"] {
            let without = Arc::new(registry.filtered(move |name| name != missing));
            let (active, available) = discovery.project(without).unwrap();
            assert!(active.get("read_files").is_none());
            assert!(available.get("read_files").is_none());
        }
        let custom = Arc::new(registry.filtered(|name| name != "read_region"))
            .with_extra(Arc::new(MockTool::new("read_region", "custom")))
            .unwrap();
        let (active, _) = discovery.project(custom).unwrap();
        assert!(active.get("read_files").is_none());

        let registered = registry
            .with_extra(Arc::new(MockTool::new("read_files", "custom")))
            .unwrap();
        let (active, _) = discovery.project(registered.clone()).unwrap();
        assert!(Arc::ptr_eq(
            &registered.get("read_files").unwrap(),
            &active.get("read_files").unwrap()
        ));
        let (active, _) = ToolDiscovery::default().project(registry.clone()).unwrap();
        assert!(active.get("read_files").is_none());
    }
}

#[tokio::test]
async fn read_files_stays_one_exchange_when_switching_to_smol_and_dropping_context() {
    let fixture = TestFixture::new();
    fixture.create_file("one.txt", "FIRST_VISIBLE");
    fixture.create_file("two.txt", "SECOND_VISIBLE");
    let mut agent = inspect_fixture(
        &fixture,
        vec![test_tool_call(
            "inspect",
            "read_files",
            r#"{"paths":["one.txt","two.txt"]}"#,
        )],
        None,
    )
    .await;
    agent.set_mode(AgentMode::Coding);
    assert!(agent.set_smol_mode(true));
    let projection = agent.context_projection_for_controls(
        &agent.messages,
        &agent.message_ids,
        &agent.context_controls,
    );
    let tools: Vec<_> = projection
        .items()
        .iter()
        .filter(|item| item.role == ContextRole::Tool)
        .collect();
    assert_eq!(tools.len(), 2);
    // Folding sibling reads for transport did not summarize either file.
    for item in &tools {
        assert_eq!(item.transform, ContextProjectionTransform::None);
    }
    let second = &tools[1].id;
    for dropped in [false, true, false] {
        let wire = agent.outgoing_messages_for(&agent.messages);
        assert_eq!(
            wire.iter()
                .filter(|row| matches!(row, ChatCompletionRequestMessage::Tool(_)))
                .count(),
            usize::from(!dropped)
        );
        let body = serde_json::to_string(&wire).unwrap();
        for marker in ["FIRST_VISIBLE", "SECOND_VISIBLE", "read_files"] {
            assert_eq!(body.contains(marker), !dropped, "{marker}");
        }
        assert!(
            agent.apply_context_control_action(second, ContextControlAction::ToggleDropNextTurn)
        );
    }
}

#[cfg(unix)]
#[tokio::test]
async fn read_files_cannot_follow_a_link_out_of_the_project() {
    let fixture = TestFixture::new();
    let outside = tempfile::tempdir().unwrap();
    let file = outside.path().join("outside.rs");
    std::fs::write(&file, "OUTSIDE_PRIVATE_FIXTURE").unwrap();
    std::os::unix::fs::symlink(&file, fixture.project_root.join("link.rs")).unwrap();
    fixture.create_file("inside.rs", "INSIDE_VISIBLE_FIXTURE");
    let agent = inspect_fixture(
        &fixture,
        vec![test_tool_call(
            "inspect",
            "read_files",
            r#"{"paths":["inside.rs","link.rs"]}"#,
        )],
        None,
    )
    .await;
    let wire = serde_json::to_string(&agent.outgoing_messages_for(&agent.messages)).unwrap();
    assert!(wire.contains("INSIDE_VISIBLE_FIXTURE"));
    assert!(wire.contains("link.rs"));
    assert!(!wire.contains("OUTSIDE_PRIVATE_FIXTURE"));
    assert!(
        !fixture
            .read_tracker
            .is_read(&file.canonicalize().unwrap())
            .await
    );
}

#[tokio::test]
async fn read_files_for_batch_writers_keeps_each_files_write_preconditions() {
    use crate::tool::Tool;

    let fixture = TestFixture::new();
    let short = fixture.create_file("short.rs", "const SHORT: usize = 0;\n");
    let long = fixture.create_file(
        "long.rs",
        &format!("{}// UNSEEN_TAIL\n", "// item\n".repeat(100)),
    );
    let write = Arc::new(crate::tool::WriteTool::new(
        fixture.project_root.clone(),
        fixture.read_tracker.clone(),
    ));
    let registry = planner_registry(&fixture).filtered(|name| !name.starts_with("plan_"));
    let registry = Arc::new(registry).with_extra(write.clone()).unwrap();
    let provider = MockProvider::new(vec![
        Ok(StreamedResponse {
            tool_calls: vec![test_tool_call(
                "sources",
                "read_files",
                r#"{"paths":["short.rs","long.rs"]}"#,
            )],
            ..StreamedResponse::default()
        }),
        Ok(StreamedResponse {
            content: "Inspected the sources.".into(),
            ..StreamedResponse::default()
        }),
    ]);
    let names = provider.tool_names();
    let mut agent = Agent::new(
        Box::new(provider),
        registry,
        empty_registry(),
        fixture.read_tracker.clone(),
        String::new(),
        fixture.project_root.clone(),
    )
    .unwrap();
    let mut input = crate::agent::UserInput::from_text("Inspect both files");
    input.discovery = crate::tool::discovery::DiscoveryMode::BatchWriter;
    agent
        .run_input(input, CancellationToken::new(), Arc::new(StdoutSink))
        .await
        .unwrap();
    assert!(
        names.lock().await[0]
            .iter()
            .any(|name| name == "read_files")
    );
    let rewrite =
        |file: &str| write.execute(serde_json::json!({"path":file,"content":"replacement\n"}));
    let refused = rewrite("long.rs").await.unwrap_err();
    assert!(
        refused.to_string().contains("only read in part"),
        "{refused:#}"
    );
    assert!(
        std::fs::read_to_string(long)
            .unwrap()
            .ends_with("// UNSEEN_TAIL\n")
    );
    rewrite("short.rs").await.unwrap();
    assert_eq!(std::fs::read_to_string(short).unwrap(), "replacement\n");
}
