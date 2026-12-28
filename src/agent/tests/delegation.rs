use super::*;
use crate::agent::ExecutionLane;
use crate::output::ToolExecutionStatus;
use crate::provider::{FinishReason, StreamTerminal, TokenUsage, ToolCall};
use crate::tool::{AgentTool, SubagentProviderConfig, SubagentRunner};
use tokio::sync::Notify;

mod access;
mod batch;
mod budget;
mod supersession;

struct ChildProvider {
    blocked: Arc<Notify>,
}

#[async_trait]
impl crate::provider::test_utils::ScriptedProvider for ChildProvider {
    async fn stream(
        &self,
        messages: &[ChatCompletionRequestMessage],
        _: &[ChatCompletionTool],
        _: CancellationToken,
        _: SharedSink,
    ) -> crate::provider::ProviderResult<StreamedResponse> {
        if messages
            .iter()
            .any(|message| matches!(message, ChatCompletionRequestMessage::Tool(_)))
        {
            // The first response has already been billed. This provider never
            // cooperates with cancellation of its second request.
            self.blocked.notify_one();
            return std::future::pending().await;
        }
        let slow = format!("{messages:?}").contains("slow-scope");
        Ok(StreamedResponse {
            content: if slow {
                String::new()
            } else {
                "Found the fast result.".into()
            },
            tool_calls: if slow {
                vec![test_tool_call("probe", "missing_probe", "{}")]
            } else {
                vec![]
            },
            terminal: StreamTerminal::Completed(FinishReason::Stop),
            usage: Some(TokenUsage {
                prompt_tokens: if slow { 11 } else { 23 },
                completion_tokens: 7,
                ..Default::default()
            }),
            ..Default::default()
        })
    }
}

#[derive(Default)]
struct CompletionSink {
    fast_done: Notify,
    delivered: StdMutex<Vec<u64>>,
    results: StdMutex<Vec<(String, ToolExecutionStatus)>>,
}

impl OutputSink for CompletionSink {
    fn queued_user_message_sent(&self, id: u64, _: &str) {
        self.delivered.lock().unwrap().push(id);
    }

    fn tool_finished(&self, id: &str, _: &str, status: ToolExecutionStatus) {
        self.results.lock().unwrap().push((id.to_owned(), status));
        if id == "fast" {
            self.fast_done.notify_one();
        }
    }
}

fn parent(fixture: &TestFixture, blocked: Arc<Notify>) -> Agent {
    parent_with_scopes(fixture, &["slow", "fast"], blocked)
}

fn parent_with_scopes(fixture: &TestFixture, scopes: &[&str], blocked: Arc<Notify>) -> Agent {
    parent_with(
        fixture,
        scopes,
        Arc::new(move |_, _| {
            let blocked = blocked.clone();
            Box::pin(async move {
                SubagentProviderConfig::new(
                    Box::new(ChildProvider { blocked }),
                    128_000,
                    PromptEstimator::heuristic(),
                    "test-model".into(),
                )
            })
        }),
    )
}

fn parent_with(
    fixture: &TestFixture,
    scopes: &[&str],
    factory: crate::tool::SubagentProviderFactory,
) -> Agent {
    let calls = scopes
        .iter()
        .map(|id| {
            test_tool_call(
                id,
                "agent",
                &format!(r#"{{"agent":"explore","prompt":"{id}-scope"}}"#),
            )
        })
        .collect();
    parent_calling(fixture, calls, factory)
}

fn parent_calling(
    fixture: &TestFixture,
    tool_calls: Vec<ToolCall>,
    factory: crate::tool::SubagentProviderFactory,
) -> Agent {
    parent_with_tools(fixture, tool_calls, factory, empty_registry())
}

fn parent_with_tools(
    fixture: &TestFixture,
    tool_calls: Vec<ToolCall>,
    factory: crate::tool::SubagentProviderFactory,
    tools: Arc<ToolRegistry>,
) -> Agent {
    let runner = SubagentRunner::new(
        factory,
        tools.clone(),
        tools,
        fixture.read_tracker.clone(),
        Arc::new(crate::tool::ProjectInfoRuntime::new(None)),
        Arc::new(crate::subagent::SubagentRegistry::new()),
        fixture.project_root.clone(),
    );
    let mut registry = ToolRegistry::new();
    registry.register(Arc::new(AgentTool::new(
        runner.clone(),
        crate::resource::agent::shared_registry(crate::resource::agent::AgentRegistry::empty()),
    )));
    let response = StreamedResponse {
        tool_calls,
        terminal: StreamTerminal::Completed(FinishReason::Stop),
        usage: Some(TokenUsage {
            prompt_tokens: 5,
            completion_tokens: 3,
            ..Default::default()
        }),
        ..Default::default()
    };
    Agent::builder(
        Box::new(MockProvider::new(vec![
            Ok(response),
            Ok(StreamedResponse {
                content: "Review complete.".into(),
                terminal: StreamTerminal::Completed(FinishReason::Stop),
                ..Default::default()
            }),
        ])),
        Arc::new(registry),
        empty_registry(),
        fixture.read_tracker.clone(),
        fixture.project_root.clone(),
    )
    .subagent_runner(Some(runner))
    .build()
    .unwrap()
}

fn replies(agent: &Agent) -> Vec<(&str, String)> {
    agent
        .messages
        .iter()
        .filter_map(|m| match m {
            ChatCompletionRequestMessage::Tool(t) => {
                Some((t.tool_call_id.as_str(), format!("{:?}", t.content)))
            }
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn parent_cancel_preserves_completed_result_and_both_child_ledgers() {
    let fixture = TestFixture::new();
    let blocked = Arc::new(Notify::new());
    let mut agent = parent(&fixture, blocked.clone());
    let storage = crate::storage::test_utils::TestStorage::new().await;
    let session = storage.start_session().await;
    agent.set_execution_lane(ExecutionLane::parent(session.to_string()));
    agent.enable_session_checkpoints(storage.storage.clone());
    let sink = Arc::new(CompletionSink::default());
    let token = CancellationToken::new();
    let run = agent.run("Inspect both scopes", token.clone(), sink.clone());
    let cancel = async {
        blocked.notified().await;
        sink.fast_done.notified().await;
        token.cancel();
    };
    let (result, ()) =
        tokio::time::timeout(Duration::from_secs(10), async { tokio::join!(run, cancel) })
            .await
            .unwrap();
    assert!(matches!(result.unwrap(), AgentRunResult::Interrupted(_)));
    let messages = replies(&agent);
    assert_eq!(
        messages.iter().map(|m| m.0).collect::<Vec<_>>(),
        ["slow", "fast"]
    );
    assert!(
        messages[1].1.contains("Found the fast result."),
        "{messages:?}"
    );
    assert_eq!(
        *sink.results.lock().unwrap(),
        [
            ("fast".to_owned(), ToolExecutionStatus::Succeeded),
            ("slow".to_owned(), ToolExecutionStatus::Interrupted),
        ]
    );
    assert_eq!(agent.usage_totals().prompt_tokens, 39);
    assert_eq!(agent.usage_totals().completion_tokens, 17);
    for id in ["fast", "slow"] {
        let turns = agent
            .usage_turns()
            .iter()
            .filter(|t| t.parent_tool_call_id.as_deref() == Some(id))
            .collect::<Vec<_>>();
        assert_eq!(turns.len(), 1);
        assert!(turns[0].launch_group_id.is_some());
    }
    assert!(!agent.has_active_subagent_runs());
}

#[tokio::test]
async fn completed_child_is_recoverable_before_its_sibling_finishes() {
    let fixture = TestFixture::new();
    let storage = crate::storage::test_utils::TestStorage::new().await;
    let session = storage.start_session().await;
    let blocked = Arc::new(Notify::new());
    let mut agent = parent(&fixture, blocked.clone());
    agent.set_execution_lane(ExecutionLane::parent(session.to_string()));
    agent.enable_session_checkpoints(storage.storage.clone());
    let sink = Arc::new(CompletionSink::default());
    {
        let run = agent.run(
            "Inspect both scopes",
            CancellationToken::new(),
            sink.clone(),
        );
        tokio::select! {
            result = run => panic!("batch unexpectedly returned: {result:?}"),
            () = async {
                blocked.notified().await;
                sink.fast_done.notified().await;
            } => {},
            () = tokio::time::sleep(Duration::from_secs(10)) => panic!("child never completed"),
        }
        // Drop the run without the normal end-of-turn snapshot.
    }
    drop(agent);
    // A busy surface may flush an older usage report after the checkpoint.
    let stale = crate::persistence::UsageStateSnapshot {
        usage: crate::agent::UsageTotals {
            prompt_tokens: 5,
            completion_tokens: 3,
            ..Default::default()
        },
        turns: Default::default(),
    };
    crate::persistence::SessionSnapshotWriter::new(&storage.storage, session)
        .persist(
            crate::persistence::SessionSnapshotData {
                transcript: &[],
                plan: &crate::plan::PlanDoc::default(),
                todos: &[],
                agent: None,
                fallback_usage: Some(&stale),
                ui_peer_delivery_receipts: &[],
                agent_peer_delivery_receipts: &[],
            },
            Default::default(),
        )
        .await
        .unwrap();
    let snapshot = storage
        .storage
        .load_runtime_session_snapshot(session)
        .await
        .unwrap()
        .unwrap();
    let mut restored = review_agent(&fixture, String::new());
    crate::persistence::restore_agent_state(&mut restored, &snapshot).await;
    let messages = replies(&restored);
    assert_eq!(messages.len(), 2);
    assert_eq!(messages[0].0, "slow");
    assert!(messages[0].1.contains("interrupted"));
    assert_eq!(messages[1].0, "fast");
    assert!(messages[1].1.contains("Found the fast result."));
    assert_eq!(restored.usage_totals().prompt_tokens, 39);
    assert_eq!(restored.usage_totals().completion_tokens, 17);
    assert_eq!(restored.usage_turns().len(), 3);
    for id in ["fast", "slow"] {
        assert_eq!(
            restored
                .usage_turns()
                .iter()
                .filter(|turn| turn.parent_tool_call_id.as_deref() == Some(id))
                .count(),
            1
        );
    }
}

#[tokio::test]
async fn tool_deadline_keeps_previously_billed_child_turns() {
    let fixture = TestFixture::new();
    let mut agent = parent(&fixture, Arc::new(Notify::new()));
    agent.budget.max_tool_duration = Some(Duration::from_secs(1));
    let sink = Arc::new(CompletionSink::default());
    let outcome = tokio::time::timeout(
        Duration::from_secs(10),
        agent.run(
            "Inspect both scopes",
            CancellationToken::new(),
            sink.clone(),
        ),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(matches!(outcome, AgentRunResult::Completed(_)));
    let messages = replies(&agent);
    assert!(messages[0].1.contains("runtime budget"));
    assert!(messages[1].1.contains("Found the fast result."));
    assert_eq!(agent.usage_totals().prompt_tokens, 39);
    assert_eq!(agent.usage_totals().completion_tokens, 17);
    assert_eq!(sink.results.lock().unwrap().len(), 2);
    assert!(!agent.has_active_subagent_runs());
}
