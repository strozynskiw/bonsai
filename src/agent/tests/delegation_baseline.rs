use super::*;
use crate::agent::ExecutionLaneKind;
use crate::provider::{FinishReason, ProviderResult, StreamTerminal, TokenUsage};
use crate::tool::{
    AgentTool, ProjectInfoRuntime, ReadTool, SubagentProviderConfig, SubagentProviderFactory,
    SubagentRunner,
};

const SCOPES: [(&str, &str); 3] = [
    ("explore", "routing.txt"),
    ("research", "storage.txt"),
    ("review", "rendering.txt"),
];

#[derive(Default)]
struct Overlap {
    active: AtomicUsize,
    peak: AtomicUsize,
}

struct ChildProvider {
    overlap: Arc<Overlap>,
    script: MockProvider,
}

#[async_trait]
impl Provider for ChildProvider {
    async fn chat_stream(
        &self,
        messages: &[ChatCompletionRequestMessage],
        tools: &[ChatCompletionTool],
        cancellation: CancellationToken,
        sink: SharedSink,
    ) -> ProviderResult<StreamedResponse> {
        let active = self.overlap.active.fetch_add(1, Ordering::SeqCst) + 1;
        self.overlap.peak.fetch_max(active, Ordering::SeqCst);
        tokio::time::sleep(Duration::from_millis(200)).await;
        self.overlap.active.fetch_sub(1, Ordering::SeqCst);
        self.script
            .chat_stream(messages, tools, cancellation, sink)
            .await
    }
}

fn response(
    tools: Vec<crate::provider::ToolCall>,
    text: String,
) -> ProviderResult<StreamedResponse> {
    let finish = if tools.is_empty() {
        FinishReason::Stop
    } else {
        FinishReason::ToolCalls
    };
    Ok(StreamedResponse {
        content: text,
        tool_calls: tools,
        terminal: StreamTerminal::Completed(finish),
        usage: Some(TokenUsage {
            prompt_tokens: 80,
            completion_tokens: 10,
            input_cache: None,
        }),
        ..StreamedResponse::default()
    })
}

#[derive(Debug)]
struct Baseline {
    elapsed: Duration,
    peak: usize,
    tokens: u64,
}

async fn run_workload(parallel: bool) -> Baseline {
    let fixture = TestFixture::new();
    for (_, path) in SCOPES {
        std::fs::write(
            fixture.project_root.join(path),
            format!("Evidence for {path}\n"),
        )
        .unwrap();
    }
    let overlap = Arc::new(Overlap::default());
    let factory: SubagentProviderFactory = {
        let overlap = overlap.clone();
        Arc::new(move |name, _| {
            let overlap = overlap.clone();
            Box::pin(async move {
                let path = SCOPES.iter().find(|(agent, _)| *agent == name).unwrap().1;
                let read = test_tool_call(
                    "read",
                    "read",
                    &serde_json::json!({"path": path}).to_string(),
                );
                let script = MockProvider::new(vec![
                    response(vec![read], String::new()),
                    response(vec![], format!("{path}:1 contains the fixture evidence.")),
                ]);
                SubagentProviderConfig::new(
                    Box::new(ChildProvider { overlap, script }),
                    16_000,
                    PromptEstimator::heuristic(),
                    "delegation-fixture".into(),
                )
            })
        })
    };
    let mut read_only = ToolRegistry::new();
    read_only.register(Arc::new(ReadTool::new(
        fixture.project_root.clone(),
        fixture.read_tracker.clone(),
    )));
    let read_only = Arc::new(read_only);
    let children = Arc::new(crate::subagent::SubagentRegistry::new());
    let runner = SubagentRunner::new(
        factory,
        read_only.clone(),
        read_only,
        fixture.read_tracker.clone(),
        Arc::new(ProjectInfoRuntime::isolated(None)),
        children.clone(),
        fixture.project_root.clone(),
    );
    let mut registry = ToolRegistry::new();
    registry.register(Arc::new(AgentTool::new(
        runner.clone(),
        crate::resource::agent::shared_registry(crate::resource::agent::AgentRegistry::empty()),
    )));
    let calls = SCOPES.map(|(name, path)| {
        test_tool_call(
            name,
            "agent",
            &serde_json::json!({"agent": name, "prompt": format!("Read only {path} and report its evidence.")}).to_string(),
        )
    });
    let mut script = if parallel {
        vec![response(calls.to_vec(), String::new())]
    } else {
        calls
            .into_iter()
            .map(|call| response(vec![call], String::new()))
            .collect()
    };
    script.push(response(vec![], "Reviewed all three scopes.".into()));
    let provider = MockProvider::new(script);
    let requests = provider.requests();
    let mut agent = Agent::builder(
        Box::new(provider),
        Arc::new(registry),
        empty_registry(),
        fixture.read_tracker.clone(),
        fixture.project_root.clone(),
    )
    .workspace_trust(crate::workspace_trust::WorkspaceTrust::Restricted)
    .subagent_runner(Some(runner))
    .build()
    .unwrap();
    let started = std::time::Instant::now();
    let result = agent
        .run(
            "Investigate the three independent scopes.",
            CancellationToken::new(),
            Arc::new(StdoutSink),
        )
        .await
        .unwrap();
    let elapsed = started.elapsed();
    assert_eq!(
        result,
        AgentRunResult::Completed("Reviewed all three scopes.".into())
    );
    let requests = requests.lock().await;
    let results = requests
        .last()
        .unwrap()
        .iter()
        .filter_map(|message| match message {
            ChatCompletionRequestMessage::Tool(tool) => Some(tool.tool_call_id.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(results, SCOPES.map(|(name, _)| name));
    drop(requests);

    let ledger_fixture = crate::storage::test_utils::TestStorage::new().await;
    let storage = &ledger_fixture.storage;
    let session = storage
        .start_session(
            &fixture.project_root,
            "codex",
            "delegation-fixture",
            crate::provider::ReasoningSelection::default(),
        )
        .await
        .unwrap();
    storage
        .sync_usage_turns_snapshot(session, agent.usage_turns())
        .await
        .unwrap();
    let snapshot = storage
        .load_session_snapshot(session)
        .await
        .unwrap()
        .unwrap();
    let turns = &snapshot.usage_turns;
    assert!(turns.iter().all(|turn| turn.delegated_parent_overlap == 0));
    let child_turns: Vec<_> = turns
        .iter()
        .filter(|turn| turn.lane_kind == ExecutionLaneKind::Subagent)
        .collect();
    assert_eq!(child_turns.len(), SCOPES.len() * 2);
    let mut group_ids = std::collections::BTreeSet::new();
    for (name, _) in SCOPES {
        let rows: Vec<_> = child_turns
            .iter()
            .filter(|turn| turn.parent_tool_call_id.as_deref() == Some(name))
            .collect();
        assert_eq!(rows.len(), 2, "{name}");
        assert_eq!(rows[0].lane_id, rows[1].lane_id);
        assert_eq!(rows[0].lane_seq + 1, rows[1].lane_seq);
        assert_eq!(rows[0].launch_group_id, rows[1].launch_group_id);
        assert_eq!(rows[0].inspection_executed, 1, "{name}");
        assert_eq!(
            children.snapshot(&rows[0].lane_id).unwrap().status,
            crate::subagent::SubagentStatus::Succeeded
        );
        group_ids.insert(rows[0].launch_group_id.as_deref().unwrap());
    }
    assert_eq!(group_ids.len(), if parallel { 1 } else { SCOPES.len() });
    let tokens = turns
        .iter()
        .map(|turn| turn.prompt_tokens.unwrap() + turn.completion_tokens.unwrap())
        .sum();
    Baseline {
        elapsed,
        peak: overlap.peak.load(Ordering::SeqCst),
        tokens,
    }
}

#[tokio::test]
#[ignore = "wall-clock qualification with a delayed mock provider; run on an otherwise idle host"]
async fn three_read_only_scopes_beat_the_serial_delegation_baseline() {
    let serial = run_workload(false).await;
    let parallel = run_workload(true).await;
    eprintln!("Serial {serial:?}\nParallel {parallel:?}");
    assert_eq!(serial.peak, 1);
    assert!(parallel.peak >= 2);
    assert!(parallel.elapsed.as_secs_f64() <= serial.elapsed.as_secs_f64() * 0.70);
    assert!(parallel.tokens * 4 <= serial.tokens * 5);
}
