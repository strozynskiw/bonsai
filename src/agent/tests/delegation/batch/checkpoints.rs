use super::*;
use crate::persistence::{AgentStateSnapshot, SnapshotTicket, flush::write_lock_for_tests};
use crate::storage::test_utils::TestStorage;

struct Probe {
    both_read: Arc<Barrier>,
    calls: Arc<[AtomicUsize; 2]>,
    slot: usize,
}

#[async_trait]
impl crate::provider::test_utils::ScriptedProvider for Probe {
    async fn stream(
        &self,
        _: &[ChatCompletionRequestMessage],
        tools: &[ChatCompletionTool],
        _: CancellationToken,
        _: SharedSink,
    ) -> crate::provider::ProviderResult<StreamedResponse> {
        let step = self.calls[self.slot].fetch_add(1, Ordering::SeqCst);
        let mut reply = StreamedResponse {
            terminal: StreamTerminal::Completed(FinishReason::Stop),
            usage: Some(TokenUsage {
                prompt_tokens: 11,
                completion_tokens: 7,
                ..Default::default()
            }),
            ..Default::default()
        };
        match step {
            0 => reply
                .tool_calls
                .push(test_tool_call("first", "read", r#"{"path":"input.txt"}"#)),
            1 if tools.is_empty() => reply.content = "Budget summary.".into(),
            1 => {
                self.both_read.wait().await;
                reply
                    .tool_calls
                    .push(test_tool_call("next", "read", r#"{"path":"next.txt"}"#));
            }
            2 => reply.content = "Inspected both files.".into(),
            _ => panic!("unexpected fourth worker call"),
        }
        Ok(reply)
    }
}

fn parent_probe(
    fixture: &TestFixture,
    call: ToolCall,
    concurrency: usize,
) -> (Agent, Arc<[AtomicUsize; 2]>) {
    fixture.create_file("input.txt", "First input.");
    fixture.create_file("next.txt", "Second input.");
    let mut tools = ToolRegistry::new();
    tools.register(Arc::new(crate::tool::ReadTool::new(
        fixture.project_root.clone(),
        fixture.read_tracker.clone(),
    )));
    let calls = Arc::new([AtomicUsize::new(0), AtomicUsize::new(0)]);
    let counts = calls.clone();
    let both_read = Arc::new(Barrier::new(concurrency));
    let next = AtomicUsize::new(0);
    let provider: crate::tool::SubagentProviderFactory = Arc::new(move |_, _| {
        let worker = Probe {
            both_read: both_read.clone(),
            calls: counts.clone(),
            slot: next.fetch_add(1, Ordering::SeqCst),
        };
        Box::pin(async move {
            SubagentProviderConfig::new(
                Box::new(worker),
                128_000,
                PromptEstimator::heuristic(),
                "test-model".into(),
            )
        })
    });
    let parent = parent_with_tools(fixture, vec![call], provider, Arc::new(tools));
    (parent, calls)
}

#[tokio::test]
async fn rejected_worker_checkpoint_also_stops_a_single_worker_on_its_first_turn() {
    let fixture = TestFixture::new();
    let db = TestStorage::new().await;
    let session = db.start_session().await;
    let mut tx = db.storage.begin_write().await.unwrap();
    sqlx::query(
        "CREATE TRIGGER reject_progress BEFORE INSERT ON usage_turns
                 WHEN NEW.lane_kind='subagent'
                 BEGIN SELECT RAISE(ABORT, 'fixture-only reason'); END",
    )
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();

    let call = test_tool_call(
        "single",
        "agent",
        r#"{"agent":"explore","prompt":"a-scope"}"#,
    );
    let (mut agent, calls) = parent_probe(&fixture, call, 1);
    agent.set_execution_lane(ExecutionLane::parent(session.to_string()));
    agent.enable_session_checkpoints(db.storage.clone());
    let sink = Arc::new(CompletionSink::default());
    let _outcome = agent
        .run("Inspect", CancellationToken::new(), sink.clone())
        .await;
    assert_eq!(calls[0].load(Ordering::SeqCst), 1);
    assert_eq!(
        *sink.results.lock().unwrap(),
        [("single".to_owned(), ToolExecutionStatus::Failed)]
    );
    let row = agent
        .usage_turns()
        .iter()
        .find(|turn| turn.parent_tool_call_id.as_deref() == Some("single"))
        .unwrap();
    assert_eq!(row.inspection_executed, 0);
    assert_eq!(row.prompt_tokens, Some(11));
    let answers = replies(&agent);
    assert!(answers[0].1.contains("Could not save worker progress"));
    assert!(!answers[0].1.contains("fixture-only reason"));

    // A later save must recover the failed result and the bill without
    // running the tool or asking the provider again.
    let mut tx = db.storage.begin_write().await.unwrap();
    sqlx::query("DROP TRIGGER reject_progress")
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    SnapshotTicket::new(&db.storage, session)
        .lock_required()
        .await
        .persist_agent_checkpoint(&AgentStateSnapshot::capture(&agent), None)
        .await
        .unwrap();
    let saved = db
        .storage
        .load_runtime_session_snapshot(session)
        .await
        .unwrap()
        .unwrap();
    let mut restored = review_agent(&fixture, String::new());
    crate::persistence::restore_agent_state(&mut restored, &saved).await;
    assert_eq!(replies(&restored), answers);
    assert_eq!(turns_of(&restored, "single"), 1);
    assert_eq!(restored.usage_totals().prompt_tokens, 16);
    assert_eq!(calls[0].load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn rejected_worker_checkpoint_stops_the_tool_and_keeps_incurred_usage() {
    check_rejection(
        "CREATE TRIGGER reject_progress BEFORE INSERT ON usage_turns
         WHEN NEW.lane_kind='subagent' AND NEW.lane_seq=2
         BEGIN SELECT RAISE(ABORT, 'fixture-only reason'); END",
        [2, 2],
    )
    .await;
}

#[tokio::test]
async fn rejected_worker_checkpoint_recovers_usage_when_a_sibling_succeeds() {
    // Both workers have read the first file. Reject the first second-response
    // save only (5 parent tokens + 3 * 11 worker tokens). The sibling's next
    // write sees the aggregate with four worker responses and can save both.
    check_rejection(
        "CREATE TRIGGER reject_progress BEFORE INSERT ON usage_turns
         WHEN NEW.lane_kind='subagent' AND NEW.lane_seq=2
          AND (SELECT prompt_token_count FROM sessions WHERE id=NEW.session_id) = 38
         BEGIN SELECT RAISE(ABORT, 'fixture-only reason'); END",
        [2, 3],
    )
    .await;
}

async fn check_rejection(trigger: &'static str, expected: [usize; 2]) {
    let fixture = TestFixture::new();
    let db = TestStorage::new().await;
    let session = db.start_session().await;
    let mut tx = db.storage.begin_write().await.unwrap();
    sqlx::query(trigger).execute(&mut *tx).await.unwrap();
    tx.commit().await.unwrap();
    let call = batch_call("group", &[("one", "a-scope", &[]), ("two", "b-scope", &[])]);
    let (mut agent, calls) = parent_probe(&fixture, call, 2);
    agent.set_execution_lane(ExecutionLane::parent(session.to_string()));
    agent.enable_session_checkpoints(db.storage.clone());
    let sink = Arc::new(CompletionSink::default());
    let _parent_result = tokio::time::timeout(
        Duration::from_secs(10),
        agent.run("Inspect", CancellationToken::new(), sink.clone()),
    )
    .await
    .expect("workers must be able to overlap");

    let mut actual = calls.each_ref().map(|n| n.load(Ordering::SeqCst));
    actual.sort_unstable();
    assert_eq!(
        actual, expected,
        "workers must stop before a third request if their checkpoint fails"
    );
    assert!(!agent.has_active_subagent_runs());
    assert_eq!(
        *sink.results.lock().unwrap(),
        [("group".to_owned(), ToolExecutionStatus::Failed)]
    );
    let total = expected.iter().sum::<usize>();
    assert_eq!(turns_of(&agent, "group"), total);
    assert_eq!(agent.usage_totals().prompt_tokens, 5 + total as u64 * 11);
    assert_eq!(agent.usage_totals().completion_tokens, 3 + total as u64 * 7);
    let answers = replies(&agent);
    let report = &answers[0].1;
    assert!(
        report.contains("Could not save worker progress"),
        "{report}"
    );
    assert!(!report.contains("fixture-only reason"));
    let mut lengths = Vec::new();
    for lane in ["sub-1", "sub-2"] {
        let rows: Vec<_> = agent
            .usage_turns()
            .iter()
            .filter(|t| t.parent_tool_call_id.as_deref() == Some("group") && t.lane_id == lane)
            .collect();
        lengths.push(rows.len());
        for (index, row) in rows.iter().enumerate() {
            assert_eq!(row.lane_seq, index + 1);
            // The final billed response has no tool, or was stopped before one.
            assert_eq!(row.inspection_executed, usize::from(index + 1 < rows.len()));
            assert_eq!(row.inspection_reused, 0);
            assert_eq!(row.inspection_rejected, 0);
        }
    }
    lengths.sort_unstable();
    assert_eq!(lengths, expected);
    let saved = db
        .storage
        .load_runtime_session_snapshot(session)
        .await
        .unwrap()
        .unwrap();
    if total == 4 {
        for name in ["one", "two"] {
            assert!(
                report.contains(&format!("{name} · explore · failed")),
                "{report}"
            );
        }
        // The rejected rows can never commit with this trigger installed.
        assert_eq!(saved.summary.prompt_token_count, 27);
        assert_eq!(saved.usage_turns.len(), 3);
        assert!(saved.usage_turns.iter().all(|t| t.lane_seq == 1));
    } else {
        assert!(report.contains("1 of 2 tasks succeeded."), "{report}");
        assert_eq!(saved.summary.prompt_token_count, 60);
        assert_eq!(saved.summary.completion_token_count, 38);
        let mut restored = review_agent(&fixture, String::new());
        crate::persistence::restore_agent_state(&mut restored, &saved).await;
        assert_eq!(replies(&restored), answers);
        assert_eq!(turns_of(&restored, "group"), 5);
    }
}

#[tokio::test]
async fn rejected_worker_checkpoint_cannot_time_out_into_a_conclusion() {
    stop_during_save(Stop::Timeout).await;
}

#[tokio::test]
async fn cancelling_during_worker_checkpoint_still_saves_the_billed_response() {
    stop_during_save(Stop::Cancel).await;
}

enum Stop {
    Timeout,
    Cancel,
}

async fn stop_during_save(stop: Stop) {
    let fixture = TestFixture::new();
    let db = TestStorage::new().await;
    let session = db.start_session().await;
    let args = serde_json::json!({"tasks":[
        {"id":"one","agent":"explore","prompt":"a-scope","limits":{"seconds":30}},
        {"id":"two","agent":"explore","prompt":"b-scope","after":["one"]}
    ]});
    let call = test_tool_call("group", "agent", &args.to_string());
    let (mut agent, calls) = parent_probe(&fixture, call, 1);
    agent.set_execution_lane(ExecutionLane::parent(session.to_string()));
    agent.enable_session_checkpoints(db.storage.clone());
    let sink = Arc::new(CompletionSink::default());

    let lock = write_lock_for_tests().await;
    let before = SnapshotTicket::new(&db.storage, session).stamp();
    let token = CancellationToken::new();
    let mut run = Box::pin(agent.run("Inspect", token.clone(), sink.clone()));
    tokio::select! {
        result = &mut run => panic!("worker ended before checkpoint: {result:?}"),
        () = async {
            while before.is_current() {
                tokio::task::yield_now().await;
            }
        } => {},
        () = tokio::time::sleep(Duration::from_secs(10)) => panic!("checkpoint never arrived"),
    }
    assert_eq!(calls.each_ref().map(|n| n.load(Ordering::SeqCst)), [1, 0]);
    // No acknowledgement can arrive while we hold the lock.
    match stop {
        Stop::Timeout => {
            tokio::time::pause();
            tokio::time::advance(Duration::from_secs(31)).await;
            tokio::task::yield_now().await;
            assert!(futures::poll!(run.as_mut()).is_pending());
            tokio::time::resume();
        }
        Stop::Cancel => {
            token.cancel();
            assert!(futures::poll!(run.as_mut()).is_pending());
        }
    }
    drop(lock);
    let parent_result = tokio::time::timeout(Duration::from_secs(10), run)
        .await
        .unwrap();
    assert_eq!(calls.each_ref().map(|n| n.load(Ordering::SeqCst)), [1, 0]);
    assert_eq!(turns_of(&agent, "group"), 1);
    assert_eq!(agent.usage_totals().prompt_tokens, 16);
    assert!(!agent.has_active_subagent_runs());
    let saved = db
        .storage
        .load_runtime_session_snapshot(session)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(saved.summary.prompt_token_count, 16);
    let workers: Vec<_> = saved
        .usage_turns
        .iter()
        .filter(|t| t.parent_tool_call_id.as_deref() == Some("group"))
        .collect();
    assert_eq!(workers.len(), 1);
    assert_eq!(workers[0].inspection_executed, 0);

    let messages = replies(&agent);
    assert_eq!(messages.len(), 1);
    match stop {
        Stop::Timeout => {
            assert_eq!(
                *sink.results.lock().unwrap(),
                [("group".to_owned(), ToolExecutionStatus::Failed)]
            );
            assert!(
                messages[0].1.contains("one · explore · failed"),
                "{messages:?}"
            );
            assert!(
                messages[0].1.contains("two · explore · skipped"),
                "{messages:?}"
            );
        }
        Stop::Cancel => {
            assert!(matches!(
                parent_result.unwrap(),
                AgentRunResult::Interrupted(_)
            ));
            assert_eq!(
                *sink.results.lock().unwrap(),
                [("group".to_owned(), ToolExecutionStatus::Interrupted)]
            );
        }
    }
}
