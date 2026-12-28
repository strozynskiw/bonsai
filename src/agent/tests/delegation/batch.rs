use super::*;
use crate::run_budget::RunBudget;

mod checkpoints;

/// Children answer at once, except those whose prompt says otherwise:
/// "slow-scope" spends one turn and then never returns.
fn factory(blocked: Arc<Notify>) -> crate::tool::SubagentProviderFactory {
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
    })
}

fn batch_call(id: &str, tasks: &[(&str, &str, &[&str])]) -> ToolCall {
    let tasks: Vec<_> = tasks
        .iter()
        .map(|(id, prompt, after)| {
            serde_json::json!({"id": id, "agent": "explore", "prompt": prompt, "after": after})
        })
        .collect();
    test_tool_call(
        id,
        "agent",
        &serde_json::json!({ "tasks": tasks }).to_string(),
    )
}

fn turns_of(agent: &Agent, call: &str) -> usize {
    agent
        .usage_turns()
        .iter()
        .filter(|turn| turn.parent_tool_call_id.as_deref() == Some(call))
        .count()
}

#[tokio::test]
async fn parent_cancel_keeps_finished_answers_and_every_childs_usage() {
    let fixture = TestFixture::new();
    let blocked = Arc::new(Notify::new());
    let call = batch_call(
        "group",
        &[
            ("first", "first-scope", &[]),
            ("stuck", "slow-scope", &["first"]),
            ("last", "last-scope", &["stuck"]),
        ],
    );
    let mut agent = parent_calling(&fixture, vec![call], factory(blocked.clone()));
    // With checkpoints on, each child's spending is saved while it runs, and
    // must not be counted again when the call settles.
    let storage = crate::storage::test_utils::TestStorage::new().await;
    let session = storage.start_session().await;
    agent.set_execution_lane(ExecutionLane::parent(session.to_string()));
    agent.enable_session_checkpoints(storage.storage.clone());
    let sink = Arc::new(CompletionSink::default());
    let token = CancellationToken::new();
    let run = agent.run("Inspect three scopes", token.clone(), sink.clone());
    let cancel = async {
        blocked.notified().await;
        token.cancel();
    };
    let (result, ()) =
        tokio::time::timeout(Duration::from_secs(10), async { tokio::join!(run, cancel) })
            .await
            .unwrap();

    assert!(matches!(result.unwrap(), AgentRunResult::Interrupted(_)));
    assert_eq!(
        *sink.results.lock().unwrap(),
        [("group".to_owned(), ToolExecutionStatus::Interrupted)]
    );
    let messages = replies(&agent);
    assert_eq!(messages.len(), 1);
    for part in [
        "interrupted",
        "first · explore · succeeded",
        "Found the fast result.",
        "stuck · explore · cancelled",
        "last · explore · cancelled",
    ] {
        assert!(messages[0].1.contains(part), "{part}: {messages:?}");
    }
    // The parent's 5, the finished child's 23 and the stopped child's 11.
    assert_eq!(agent.usage_totals().prompt_tokens, 39);
    assert_eq!(agent.usage_totals().completion_tokens, 17);
    assert_eq!(turns_of(&agent, "group"), 2);
    assert!(!agent.has_active_subagent_runs());
}

#[tokio::test]
async fn concurrent_children_of_one_call_are_each_counted_once() {
    let fixture = TestFixture::new();
    let call = batch_call(
        "group",
        &[
            ("a", "a-scope", &[]),
            ("b", "b-scope", &[]),
            ("c", "c-scope", &["a", "b"]),
        ],
    );
    let mut agent = parent_calling(&fixture, vec![call], factory(Arc::new(Notify::new())));
    let storage = crate::storage::test_utils::TestStorage::new().await;
    let session = storage.start_session().await;
    agent.set_execution_lane(ExecutionLane::parent(session.to_string()));
    agent.enable_session_checkpoints(storage.storage.clone());
    let sink = Arc::new(CompletionSink::default());
    let outcome = agent
        .run("Inspect", CancellationToken::new(), sink.clone())
        .await
        .unwrap();

    assert!(matches!(outcome, AgentRunResult::Completed(_)));
    assert_eq!(agent.usage_totals().prompt_tokens, 5 + 3 * 23);
    assert_eq!(turns_of(&agent, "group"), 3);
    assert_eq!(
        *sink.results.lock().unwrap(),
        [("group".to_owned(), ToolExecutionStatus::Succeeded)]
    );
}

#[tokio::test]
async fn child_inspections_reach_the_saved_batch_once_per_worker() {
    let fixture = TestFixture::new();
    // The full read must exceed its reuse pointer to save any characters.
    fixture.create_file(
        "input.txt",
        &"Only the worker may read this line.\n".repeat(64),
    );
    let storage = crate::storage::test_utils::TestStorage::new().await;
    let session = storage.start_session().await;
    let provider: crate::tool::SubagentProviderFactory = Arc::new(move |_, _| {
        Box::pin(async move {
            let replies = ["first", "again", "answer"].map(|id| {
                let mut reply = StreamedResponse {
                    terminal: StreamTerminal::Completed(FinishReason::Stop),
                    usage: Some(TokenUsage {
                        prompt_tokens: 11,
                        completion_tokens: 7,
                        ..Default::default()
                    }),
                    ..Default::default()
                };
                if id == "answer" {
                    reply.content = "Inspected input.txt.".into();
                } else {
                    reply.content = "Inspection dependency: worker-private note".into();
                    reply
                        .tool_calls
                        .push(test_tool_call(id, "read", r#"{"path":"input.txt"}"#));
                }
                Ok(reply)
            });
            SubagentProviderConfig::new(
                Box::new(MockProvider::new(replies.into())),
                128_000,
                PromptEstimator::heuristic(),
                "test-model".into(),
            )
        })
    });
    let mut previous = Vec::new();
    for (round, id) in ["original", "resumed"].into_iter().enumerate() {
        let call = batch_call(id, &[("one", "a-scope", &[]), ("two", "b-scope", &[])]);
        let mut tools = ToolRegistry::new();
        tools.register(Arc::new(crate::tool::ReadTool::new(
            fixture.project_root.clone(),
            fixture.read_tracker.clone(),
        )));
        let mut agent = parent_with_tools(&fixture, vec![call], provider.clone(), Arc::new(tools));
        agent.set_execution_lane(ExecutionLane::parent(session.to_string()));
        agent.enable_session_checkpoints(storage.storage.clone());
        agent.restore_usage_turns(previous.clone());
        let reply = agent
            .run("Inspect", CancellationToken::new(), Arc::new(StdoutSink))
            .await
            .unwrap();
        assert!(matches!(reply, AgentRunResult::Completed(_)));
        assert_eq!(agent.usage_totals().prompt_tokens, 5 + 6 * 11);
        assert_eq!(turns_of(&agent, id), 6);

        // Settlement checkpoints all the children before the parent's final response.
        let saved = storage
            .storage
            .load_runtime_session_snapshot(session)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(saved.usage_turns[..previous.len()], previous);
        let rows: Vec<_> = saved
            .usage_turns
            .iter()
            .filter(|t| t.parent_tool_call_id.as_deref() == Some(id))
            .collect();
        assert_eq!(rows.len(), 6);
        for lane in ["sub-1", "sub-2"] {
            let worker: Vec<_> = rows.iter().filter(|t| t.lane_id == lane).collect();
            assert_eq!(worker.len(), 3);
            assert_eq!(worker[0].lane_seq, 1 + 3 * round);
            assert_eq!(worker[0].inspection_executed, 1);
            assert!(worker[0].inspection_returned_chars > 0);
            assert_eq!(worker[1].inspection_reused, 1);
            assert!(worker[1].inspection_avoided_chars > 0);
            for row in &worker[..2] {
                let batch = row.inspection_batch.as_ref().unwrap();
                assert_eq!(batch.emitted_calls, 1);
                assert!(batch.dependency_reason.is_none());
            }
            assert!(worker[2].inspection_batch.is_none());
        }
        previous = saved.usage_turns;
    }
}

#[tokio::test]
async fn a_batch_gets_the_whole_width_to_itself() {
    // Two single calls may run together. The batch between them divides the
    // same two slots among its own tasks, so it waits for its turn.
    #[derive(Default)]
    struct Peak {
        now: std::sync::atomic::AtomicUsize,
        most: std::sync::atomic::AtomicUsize,
    }
    struct Counting(Arc<Peak>);
    #[async_trait]
    impl crate::provider::test_utils::ScriptedProvider for Counting {
        async fn stream(
            &self,
            _: &[ChatCompletionRequestMessage],
            _: &[ChatCompletionTool],
            _: CancellationToken,
            _: SharedSink,
        ) -> crate::provider::ProviderResult<StreamedResponse> {
            use std::sync::atomic::Ordering::SeqCst;
            let now = self.0.now.fetch_add(1, SeqCst) + 1;
            self.0.most.fetch_max(now, SeqCst);
            tokio::time::sleep(Duration::from_millis(30)).await;
            self.0.now.fetch_sub(1, SeqCst);
            Ok(StreamedResponse {
                content: "Done.".into(),
                terminal: StreamTerminal::Completed(FinishReason::Stop),
                ..Default::default()
            })
        }
    }
    let fixture = TestFixture::new();
    let single = |id: &str| test_tool_call(id, "agent", r#"{"agent":"explore","prompt":"look"}"#);
    let group = batch_call(
        "group",
        &[
            ("a", "a", &[]),
            ("b", "b", &[]),
            ("c", "c", &[]),
            ("d", "d", &[]),
        ],
    );
    let peak = Arc::new(Peak::default());
    let shared = peak.clone();
    let mut agent = parent_calling(
        &fixture,
        vec![single("one"), single("two"), group, single("three")],
        Arc::new(move |_, _| {
            let provider = Counting(shared.clone());
            Box::pin(async move {
                SubagentProviderConfig::new(
                    Box::new(provider),
                    128_000,
                    PromptEstimator::heuristic(),
                    "test-model".into(),
                )
            })
        }),
    );
    agent.set_run_budget(RunBudget {
        max_parallel_subagents: Some(2),
        ..Default::default()
    });
    agent
        .run(
            "Inspect",
            CancellationToken::new(),
            Arc::new(CompletionSink::default()),
        )
        .await
        .unwrap();

    assert_eq!(peak.most.load(std::sync::atomic::Ordering::SeqCst), 2);
    let messages = replies(&agent);
    assert_eq!(
        messages.iter().map(|m| m.0).collect::<Vec<_>>(),
        ["one", "two", "group", "three"]
    );
    assert!(messages[2].1.contains("4 of 4 tasks succeeded."));
}

#[tokio::test]
async fn a_batch_cannot_outspend_the_session() {
    // The parent spends 8 of 60. Two children take 30 each, more than the
    // third was left, so the session ends at its limit instead of beyond it.
    let fixture = TestFixture::new();
    let call = batch_call(
        "group",
        &[
            ("a", "a-scope", &[]),
            ("b", "b-scope", &[]),
            ("c", "c-scope", &["a", "b"]),
        ],
    );
    let mut agent = parent_calling(&fixture, vec![call], factory(Arc::new(Notify::new())));
    agent.set_run_budget(RunBudget {
        max_session_billed_tokens: Some(60),
        ..Default::default()
    });
    let outcome = agent
        .run(
            "Inspect",
            CancellationToken::new(),
            Arc::new(CompletionSink::default()),
        )
        .await;

    assert!(
        outcome
            .unwrap_err()
            .is::<crate::run_budget::RunBudgetExhaustion>()
    );
    assert_eq!(turns_of(&agent, "group"), 2);
    assert_eq!(agent.usage.exact_session_billed_tokens(), Some(68));
}
