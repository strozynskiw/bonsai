use super::*;
use crate::provider::ToolCall;
use crate::resource::agent::{AgentRegistry, shared_registry};
use crate::tool::WriteTool;
use tokio::sync::Semaphore;

fn delegation(id: &str, name: &str, target: &str, detached: bool) -> ToolCall {
    test_tool_call(
        id,
        name,
        &serde_json::json!({
            "agent":target, "prompt":id, "run_in_background":detached
        })
        .to_string(),
    )
}

fn checkout(
    fixture: &TestFixture,
    factory: crate::tool::SubagentProviderFactory,
) -> (Arc<ToolRegistry>, SubagentRunner) {
    for (name, grant) in [("fixer", "Write"), ("unresolved", "missing_tool")] {
        fixture.create_file(&format!(".bonsai/agents/{name}.md"),
            &format!("---\nname: {name}\ndescription: test agent\ntools: [{grant}]\n---\nFollow the assignment."));
    }
    let custom =
        AgentRegistry::load_from(&fixture.project_root, &fixture.project_root.join("home"));
    let write = Arc::new(WriteTool::new(
        fixture.project_root.clone(),
        fixture.read_tracker.clone(),
    ));
    let mut full = ToolRegistry::new();
    full.register(write.clone());
    let runner = SubagentRunner::new(
        factory,
        empty_registry(),
        Arc::new(full),
        fixture.read_tracker.clone(),
        Arc::new(crate::tool::ProjectInfoRuntime::new(None)),
        Arc::new(crate::subagent::SubagentRegistry::new()),
        fixture.project_root.clone(),
    )
    .with_background_wake();
    let mut registry = ToolRegistry::new();
    registry.register(write);
    registry.register(Arc::new(AgentTool::new(
        runner.clone(),
        shared_registry(Arc::new(custom)),
    )));
    (Arc::new(registry), runner)
}

#[tokio::test]
async fn only_resolved_readers_share_a_batch_across_both_delegation_names() {
    let fixture = TestFixture::new();
    let (registry, _) = checkout(
        &fixture,
        Arc::new(|_, _| panic!("planning launched a provider")),
    );
    let registry = registry.snapshot_for_batch(["task", "agent"]);
    let first = delegation("a", "agent", "explore", false);
    let last = delegation("b", "task", "research", false);
    for middle in [
        delegation("writer", "task", "fixer", false),
        delegation("detached-writer", "agent", "fixer", true),
        delegation("unknown", "agent", "missing", false),
        delegation("unknown-grant", "task", "unresolved", false),
        test_tool_call("malformed", "task", "{"),
        test_tool_call("write", "write", r#"{"file_path":"out","content":"x"}"#),
        test_tool_call("edit", "edit", r#""{\"path\":\"out\"}""#),
    ] {
        for yolo in [false, true] {
            let calls = [first.clone(), middle.clone(), last.clone()];
            let plan = tool_call_batches_with_yolo(
                &calls,
                &registry,
                &fixture.project_root,
                yolo,
                &Default::default(),
            );
            assert_eq!(
                plan.iter().map(Vec::len).collect::<Vec<_>>(),
                [1, 1, 1],
                "{}",
                middle.id
            );
        }
    }
    let plan = tool_call_batches(&[first, last], &registry, &fixture.project_root);
    assert_eq!(plan.len(), 1);
}

fn response(calls: Vec<ToolCall>) -> StreamedResponse {
    StreamedResponse {
        content: if calls.is_empty() {
            "Done.".into()
        } else {
            String::new()
        },
        tool_calls: calls,
        terminal: StreamTerminal::Completed(FinishReason::Stop),
        ..Default::default()
    }
}

#[tokio::test]
async fn detached_readers_finish_before_parent_and_child_writes_in_the_same_checkout() {
    let fixture = TestFixture::new();
    let entered = Arc::new(Semaphore::new(0));
    let release = Arc::new(Semaphore::new(0));
    let (registry, runner) = checkout(
        &fixture,
        Arc::new({
            let entered = entered.clone();
            let release = release.clone();
            move |name, _| {
                let entered = entered.clone();
                let release = release.clone();
                Box::pin(async move {
                    let mut responses = Vec::new();
                    if name == "fixer" {
                        responses.push(Ok(response(vec![test_tool_call(
                            "mutate",
                            "write",
                            r#"{"path":"child.txt","content":"child"}"#,
                        )])));
                    } else {
                        entered.add_permits(1);
                        release.acquire().await.unwrap().forget();
                    }
                    responses.push(Ok(response(vec![])));
                    SubagentProviderConfig::new(
                        Box::new(MockProvider::new(responses)),
                        128_000,
                        PromptEstimator::heuristic(),
                        "test".into(),
                    )
                })
            }
        }),
    );
    let calls = vec![
        delegation("first", "agent", "explore", true),
        delegation("second", "task", "research", true),
        test_tool_call(
            "parent",
            "write",
            r#"{"file_path":"parent.txt","content":"parent"}"#,
        ),
        delegation("missing", "task", "unknown", false),
        delegation("writer", "agent", "fixer", false),
    ];
    let mut agent = Agent::builder(
        Box::new(MockProvider::new(vec![Ok(response(calls))])),
        registry,
        empty_registry(),
        fixture.read_tracker.clone(),
        fixture.project_root.clone(),
    )
    .subagent_runner(Some(runner.clone()))
    .build()
    .unwrap();
    let sink = Arc::new(CaptureSink::default());
    let run = agent.run(
        "Delegate the two reads and write both files.",
        CancellationToken::new(),
        sink.clone(),
    );
    let observe = async {
        entered.acquire_many(2).await.unwrap().forget();
        for expected in [2, 1] {
            assert_eq!(sink.tool_starts().len(), 2);
            assert!(!fixture.project_root.join("parent.txt").exists());
            assert!(!fixture.project_root.join("child.txt").exists());
            release.add_permits(1);
            while runner
                .subagents()
                .list_detached()
                .iter()
                .filter(|s| !s.status.is_finished())
                .count()
                == expected
            {
                tokio::task::yield_now().await;
            }
        }
    };
    let (result, ()) = tokio::time::timeout(Duration::from_secs(10), async {
        tokio::join!(run, observe)
    })
    .await
    .unwrap();
    assert!(
        matches!(result.unwrap(),AgentRunResult::Waiting(crate::agent::WaitReason::Subagents(ids)) if ids.len()==2)
    );
    assert_eq!(
        runner.subagents().list().len(),
        3,
        "unknown target must not launch"
    );
    assert!(!runner.has_active_runs());
    assert!(replies(&agent)[3].1.contains("Unknown agent"));
    for name in ["parent", "child"] {
        assert_eq!(
            std::fs::read_to_string(fixture.project_root.join(format!("{name}.txt"))).unwrap(),
            name
        );
    }
}
