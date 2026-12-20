use super::*;
use crate::agent::UserInput;
use crate::goal::GoalState;
use crate::subagent::SubagentStatus;

fn send(sender: &mpsc::UnboundedSender<QueuedUserMessageCommand>, id: u64, text: &str) {
    sender
        .send(QueuedUserMessageCommand::Send(QueuedUserMessage {
            id,
            display_text: text.into(),
            transcript_text: text.into(),
            input: UserInput::from_text(text),
        }))
        .unwrap();
}

#[tokio::test]
async fn replacement_preserves_finished_child_stops_active_child_and_skips_next_wave() {
    let fixture = TestFixture::new();
    let blocked = Arc::new(Notify::new());
    let mut agent = parent_with_scopes(&fixture, &["slow", "fast", "pending"], blocked.clone());
    agent.set_run_budget(crate::run_budget::RunBudget {
        max_parallel_subagents: Some(2),
        max_session_billed_tokens: Some(100_000),
        ..Default::default()
    });
    let storage = crate::storage::test_utils::TestStorage::new().await;
    let session = storage.start_session().await;
    agent.set_execution_lane(ExecutionLane::parent(session.to_string()));
    agent.enable_session_checkpoints(storage.storage.clone());
    let sink = Arc::new(CompletionSink::default());
    let token = CancellationToken::new();
    let (sender, receiver) = mpsc::unbounded_channel();
    let run = agent.run_with_queue(
        UserInput::from_text("Inspect three scopes"),
        token.clone(),
        sink.clone(),
        receiver,
    );
    let steer = async {
        blocked.notified().await;
        sink.fast_done.notified().await;
        send(
            &sender,
            1,
            "Stop the previous task. Summarize what you found.",
        );
    };
    let (result, ()) =
        tokio::time::timeout(Duration::from_secs(10), async { tokio::join!(run, steer) })
            .await
            .expect("supersession waited for a noncooperative provider");
    assert!(matches!(result.unwrap(), AgentRunResult::Completed(_)));
    assert!(!token.is_cancelled());
    assert!(!agent.has_active_subagent_runs());
    let children = agent.subagent_runner.as_ref().unwrap().subagents().list();
    assert_eq!(children.len(), 2);
    assert!(children.iter().any(
        |c| c.tool_call_id.as_deref() == Some("slow") && c.status == SubagentStatus::Cancelled
    ));
    assert!(children.iter().any(
        |c| c.tool_call_id.as_deref() == Some("fast") && c.status == SubagentStatus::Succeeded
    ));
    assert_eq!(*sink.delivered.lock().unwrap(), [1]);
    assert_eq!(
        *sink.results.lock().unwrap(),
        [
            ("fast".to_string(), ToolExecutionStatus::Succeeded),
            ("slow".to_string(), ToolExecutionStatus::Interrupted),
            ("pending".to_string(), ToolExecutionStatus::Skipped),
        ]
    );
    let messages = replies(&agent);
    assert_eq!(
        messages.iter().map(|m| m.0).collect::<Vec<_>>(),
        ["slow", "fast", "pending"]
    );
    assert!(messages[0].1.contains("interrupted"));
    assert!(messages[1].1.contains("Found the fast result."));
    assert!(messages[2].1.contains("skipped"));
    let turns = agent
        .usage_turns()
        .iter()
        .filter_map(|turn| {
            Some((
                turn.parent_tool_call_id.as_deref()?,
                turn.prompt_tokens?,
                turn.completion_tokens?,
            ))
        })
        .collect::<Vec<_>>();
    assert_eq!(turns.len(), 2);
    assert!(turns.contains(&("slow", 11, 7)));
    assert!(turns.contains(&("fast", 23, 7)));
}

#[tokio::test]
async fn pause_and_immediate_resume_cancel_the_old_generation_during_its_last_wave() {
    let fixture = TestFixture::new();
    let blocked = Arc::new(Notify::new());
    let mut agent = parent(&fixture, blocked.clone());
    let goal = agent.goal.clone();
    let record = goal.set("Inspect both scopes").await.unwrap();
    let sink = Arc::new(CompletionSink::default());
    let run = agent.run(
        "Inspect both scopes",
        CancellationToken::new(),
        sink.clone(),
    );
    let resume = async {
        blocked.notified().await;
        sink.fast_done.notified().await;
        goal.transition(&record.id, GoalState::Paused, None)
            .await
            .unwrap();
        goal.transition(&record.id, GoalState::Active, None)
            .await
            .unwrap();
    };
    let (result, ()) =
        tokio::time::timeout(Duration::from_secs(10), async { tokio::join!(run, resume) })
            .await
            .unwrap();
    assert!(matches!(result.unwrap(), AgentRunResult::Interrupted(_)));
    assert_eq!(goal.snapshot().await.unwrap().state, GoalState::Active);
    assert!(!agent.has_active_subagent_runs());
    assert_eq!(agent.usage_totals().prompt_tokens, 39);
    assert_eq!(agent.usage_totals().completion_tokens, 17);
    assert_eq!(sink.results.lock().unwrap().len(), 2);
    assert!(replies(&agent)[1].1.contains("Found the fast result."));
}

#[tokio::test]
async fn additions_and_withdrawn_replacements_leave_active_research_running() {
    let fixture = TestFixture::new();
    let started = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let mut agent = parent_with(
        &fixture,
        &["fast"],
        Arc::new({
            let started = started.clone();
            let release = release.clone();
            move |_, _| {
                let release = release.clone();
                started.notify_one();
                Box::pin(async move {
                    release.notified().await;
                    SubagentProviderConfig::new(
                        Box::new(ChildProvider {
                            blocked: Arc::new(Notify::new()),
                        }),
                        128_000,
                        PromptEstimator::heuristic(),
                        "test".into(),
                    )
                })
            }
        }),
    );
    let sink = Arc::new(CompletionSink::default());
    let (sender, receiver) = mpsc::unbounded_channel();
    let run = agent.run_with_queue(
        UserInput::from_text("Inspect the scope"),
        CancellationToken::new(),
        sink.clone(),
        receiver,
    );
    let follow_up = async {
        started.notified().await;
        send(&sender, 1, "Also check the tests.");
        send(&sender, 2, "Scratch that. Do this instead.");
        sender.send(QueuedUserMessageCommand::Cancel(2)).unwrap();
        tokio::task::yield_now().await;
        send(&sender, 3, "Please include the file names.");
        sender.send(QueuedUserMessageCommand::Cancel(1)).unwrap();
        drop(sender);
        release.notify_one();
    };
    let (result, ()) = tokio::time::timeout(Duration::from_secs(10), async {
        tokio::join!(run, follow_up)
    })
    .await
    .unwrap();
    assert!(matches!(result.unwrap(), AgentRunResult::Completed(_)));
    assert_eq!(*sink.delivered.lock().unwrap(), [3]);
    assert_eq!(
        *sink.results.lock().unwrap(),
        [("fast".to_string(), ToolExecutionStatus::Succeeded)]
    );
    assert!(replies(&agent)[0].1.contains("Found the fast result."));
}
