use super::*;
use crate::agent::{ExecutionLane, UserInput};
use crate::goal::GoalState;

fn goal_agent(fixture: &TestFixture, responses: Vec<StreamedResponse>) -> Agent {
    Agent::new(
        Box::new(MockProvider::new(responses.into_iter().map(Ok).collect())),
        empty_registry(),
        empty_registry(),
        fixture.read_tracker.clone(),
        String::new(),
        fixture.project_root.clone(),
    )
    .unwrap()
}

#[tokio::test]
async fn resumed_goal_does_not_launch_remaining_old_run_tool_batches() {
    struct PauseResumeTool {
        goal: crate::goal::GoalService,
        id: String,
    }

    #[async_trait]
    impl Tool for PauseResumeTool {
        fn name(&self) -> &str {
            "pause_resume_test"
        }
        fn description(&self) -> &str {
            "Change the goal generation"
        }
        fn parameters_schema(&self) -> serde_json::Value {
            serde_json::json!({"type":"object"})
        }
        fn parallel_policy(&self) -> crate::tool::ParallelPolicy {
            crate::tool::ParallelPolicy::Serialized
        }
        async fn execute(&self, _: serde_json::Value) -> anyhow::Result<ToolOutput> {
            self.goal
                .transition(&self.id, GoalState::Paused, None)
                .await?;
            self.goal
                .transition(&self.id, GoalState::Active, None)
                .await?;
            Ok(ToolOutput::Text("Goal resumed".into()))
        }
    }

    struct LaterTool(Arc<AtomicUsize>);
    #[async_trait]
    impl Tool for LaterTool {
        fn name(&self) -> &str {
            "later_test"
        }
        fn description(&self) -> &str {
            "Record whether the later tool executed"
        }
        fn parameters_schema(&self) -> serde_json::Value {
            serde_json::json!({"type":"object"})
        }
        fn parallel_policy(&self) -> crate::tool::ParallelPolicy {
            crate::tool::ParallelPolicy::Serialized
        }
        async fn execute(&self, _: serde_json::Value) -> anyhow::Result<ToolOutput> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(ToolOutput::Text("Executed".into()))
        }
    }

    let fixture = TestFixture::new();
    let goal = crate::goal::GoalService::default();
    let record = goal.set("Perform two steps").await.unwrap();
    let later_calls = Arc::new(AtomicUsize::new(0));
    let mut registry = ToolRegistry::new();
    registry.register(Arc::new(PauseResumeTool {
        goal: goal.clone(),
        id: record.id.clone(),
    }));
    registry.register(Arc::new(LaterTool(later_calls.clone())));
    let registry = Arc::new(registry);
    let response = StreamedResponse {
        tool_calls: vec![
            test_tool_call("first", "pause_resume_test", "{}"),
            test_tool_call("later", "later_test", "{}"),
        ],
        ..StreamedResponse::default()
    };
    assert_eq!(
        tool_call_batches(&response.tool_calls, &registry, &fixture.project_root).len(),
        2
    );
    let mut agent = Agent::new(
        Box::new(MockProvider::new(vec![Ok(response)])),
        registry.clone(),
        registry,
        fixture.read_tracker.clone(),
        String::new(),
        fixture.project_root.clone(),
    )
    .unwrap();
    agent.goal = goal.clone();
    let result = agent
        .run(
            "Perform two steps",
            CancellationToken::new(),
            Arc::new(StdoutSink),
        )
        .await
        .unwrap();
    assert!(matches!(result, AgentRunResult::Interrupted(_)));
    assert!(
        later_calls.load(Ordering::SeqCst) == 0,
        "stale batch must not run"
    );
    let current = goal.snapshot().await.unwrap();
    assert_eq!(current.id, record.id);
    assert_eq!(current.state, GoalState::Active);
}

#[tokio::test]
async fn paused_and_resumed_goal_rejects_old_provider_response() {
    struct PauseResumeProvider {
        goal: crate::goal::GoalService,
        id: String,
    }

    #[async_trait]
    impl crate::provider::test_utils::ScriptedProvider for PauseResumeProvider {
        async fn stream(
            &self,
            _messages: &[ChatCompletionRequestMessage],
            _tools: &[ChatCompletionTool],
            _cancellation_token: CancellationToken,
            _sink: SharedSink,
        ) -> crate::provider::ProviderResult<StreamedResponse> {
            self.goal
                .transition(&self.id, GoalState::Paused, None)
                .await
                .unwrap();
            self.goal
                .transition(&self.id, GoalState::Active, None)
                .await
                .unwrap();
            Ok(StreamedResponse {
                tool_calls: vec![test_tool_call("stale", "read", r#"{"path":"file.txt"}"#)],
                ..StreamedResponse::default()
            })
        }
    }

    let fixture = TestFixture::new();
    std::fs::write(fixture.project_root.join("file.txt"), "content").unwrap();
    let goal = crate::goal::GoalService::default();
    let record = goal.set("Review file.txt").await.unwrap();
    let mut registry = ToolRegistry::new();
    registry.register(Arc::new(crate::tool::ReadTool::new(
        fixture.project_root.clone(),
        fixture.read_tracker.clone(),
    )));
    let registry = Arc::new(registry);
    let mut agent = Agent::new(
        Box::new(PauseResumeProvider {
            goal: goal.clone(),
            id: record.id.clone(),
        }),
        registry.clone(),
        registry,
        fixture.read_tracker.clone(),
        String::new(),
        fixture.project_root.clone(),
    )
    .unwrap();
    agent.goal = goal.clone();
    let sink = Arc::new(CaptureSink::default());
    let result = agent
        .run("Review file.txt", CancellationToken::new(), sink.clone())
        .await
        .unwrap();
    assert!(matches!(result, AgentRunResult::Interrupted(_)));
    assert!(
        sink.tool_starts().is_empty(),
        "stale tool call must not execute"
    );
    let current = goal.snapshot().await.unwrap();
    assert_eq!(current.id, record.id);
    assert_eq!(current.state, GoalState::Active);
}

#[tokio::test]
async fn progress_reply_cannot_complete_a_goal_without_an_explicit_claim() {
    let fixture = TestFixture::new();
    let responses = (0..3)
        .map(|_| StreamedResponse {
            content: "Here is the progress so far.".into(),
            ..StreamedResponse::default()
        })
        .collect();
    let mut agent = goal_agent(&fixture, responses);
    agent.goal.set("Explain the project").await.unwrap();
    let result = agent
        .run(
            "Explain the project",
            CancellationToken::new(),
            Arc::new(StdoutSink),
        )
        .await
        .unwrap();
    assert!(matches!(result, AgentRunResult::Incomplete { .. }));
    assert_eq!(
        agent.goal.snapshot().await.unwrap().state,
        GoalState::Paused
    );
    let trace = agent.completion_guard_trace().unwrap();
    assert!(
        trace
            .attempts
            .last()
            .unwrap()
            .gaps
            .contains(&crate::agent::CompletionGap::GoalCompletionUnconfirmed)
    );
}

#[tokio::test]
async fn completion_claim_must_be_standalone_and_follow_the_work() {
    let fixture = TestFixture::new();
    std::fs::write(fixture.project_root.join("file.txt"), "content\n").unwrap();
    let mut registry = ToolRegistry::new();
    registry.register(Arc::new(crate::tool::ReadTool::new(
        fixture.project_root.clone(),
        fixture.read_tracker.clone(),
    )));
    let registry = Arc::new(registry);
    let claim = || test_tool_call("claim", "goal_complete", r#"{"evidence":"File reviewed"}"#);
    let responses = vec![
        StreamedResponse {
            tool_calls: vec![
                claim(),
                test_tool_call("read", "read", r#"{"path":"file.txt"}"#),
            ],
            ..StreamedResponse::default()
        },
        StreamedResponse {
            content: "Reviewed the file.".into(),
            ..StreamedResponse::default()
        },
        StreamedResponse {
            tool_calls: vec![claim()],
            ..StreamedResponse::default()
        },
        StreamedResponse {
            content: "Reviewed the file.".into(),
            ..StreamedResponse::default()
        },
    ];
    let provider = MockProvider::new(responses.into_iter().map(Ok).collect());
    let tool_names = provider.tool_names();
    let mut agent = Agent::new(
        Box::new(provider),
        registry.clone(),
        registry,
        fixture.read_tracker.clone(),
        String::new(),
        fixture.project_root.clone(),
    )
    .unwrap();
    agent.goal.set("Review file.txt").await.unwrap();
    let result = agent
        .run(
            "Review file.txt",
            CancellationToken::new(),
            Arc::new(StdoutSink),
        )
        .await
        .unwrap();
    assert!(matches!(result, AgentRunResult::Completed(_)));
    let trace = agent.completion_guard_trace().unwrap();
    assert!(
        trace.attempts[0]
            .gaps
            .contains(&crate::agent::CompletionGap::GoalCompletionUnconfirmed)
    );
    assert_eq!(
        agent.goal.snapshot().await.unwrap().state,
        GoalState::Complete
    );
    assert!(
        tool_names
            .lock()
            .await
            .iter()
            .all(|names| names.iter().any(|name| name == "goal_complete"))
    );
    assert!(
        !agent
            .active_tool_schema()
            .names()
            .iter()
            .any(|name| name == "goal_complete")
    );
}

#[tokio::test]
async fn completion_claim_alone_does_not_count_as_requested_work() {
    let fixture = TestFixture::new();
    let responses = vec![
        StreamedResponse {
            tool_calls: vec![test_tool_call(
                "claim",
                "goal_complete",
                r#"{"evidence":"Done"}"#,
            )],
            ..StreamedResponse::default()
        },
        StreamedResponse {
            content: "Done.".into(),
            ..StreamedResponse::default()
        },
        StreamedResponse {
            content: "Done.".into(),
            ..StreamedResponse::default()
        },
    ];
    let mut agent = goal_agent(&fixture, responses);
    agent.goal.set("Review the files").await.unwrap();
    let result = agent
        .run(
            "Review the files",
            CancellationToken::new(),
            Arc::new(StdoutSink),
        )
        .await
        .unwrap();
    assert!(matches!(result, AgentRunResult::Incomplete { .. }));
    let trace = agent.completion_guard_trace().unwrap();
    assert!(
        trace
            .attempts
            .last()
            .unwrap()
            .gaps
            .contains(&crate::agent::CompletionGap::RequestedActionMissing)
    );
}

#[tokio::test]
async fn goal_requires_a_current_claim_and_new_steering_revokes_it() {
    use crate::agent::completion::CompletionGuardVerdict;

    let fixture = TestFixture::new();
    let mut agent = goal_agent(&fixture, vec![]);
    agent.goal.set("Review all four files").await.unwrap();
    let lease = agent.goal.active_run_lease().await.unwrap();
    agent.goal_run_lease = Some(lease.clone());
    agent.begin_inferred_completion_task("Review all four files");
    agent.note_completion_action();
    assert!(matches!(
        agent.completion_guard_verdict("Reviewed the files.").await,
        CompletionGuardVerdict::Continue { .. }
    ));
    agent.goal.claim_completion(&lease).await.unwrap();
    assert!(matches!(
        agent
            .completion_guard_verdict("Reviewed all four files.")
            .await,
        CompletionGuardVerdict::Accept
    ));
    agent.note_completion_workspace_mutation();
    assert!(!agent.goal.completion_claimed(&lease).await);
    agent.goal.claim_completion(&lease).await.unwrap();
    agent.merge_completion_steering("Also check the tests.");
    assert!(!agent.goal.completion_claimed(&lease).await);
}

#[tokio::test]
async fn explicit_unfinished_goal_work_triggers_recovery_before_completion() {
    use crate::agent::completion::{CompletionGap, CompletionGuardVerdict};

    let fixture = TestFixture::new();
    let mut agent = goal_agent(&fixture, vec![]);
    agent.goal.set("Review all four files").await.unwrap();
    let lease = agent.goal.active_run_lease().await.unwrap();
    agent.goal.claim_completion(&lease).await.unwrap();
    agent.goal_run_lease = Some(lease);
    agent.begin_inferred_completion_task("Review all four files");
    agent.note_completion_action();

    let verdict = agent
        .completion_guard_verdict("I reviewed README.md. The other three files remain unreviewed.")
        .await;
    assert!(matches!(verdict, CompletionGuardVerdict::Continue { .. }));
    let trace = agent.completion_guard_trace().unwrap();
    assert!(
        trace.attempts[0]
            .gaps
            .contains(&CompletionGap::GoalWorkRemaining)
    );
    assert!(matches!(
        agent
            .completion_guard_verdict("All four files were reviewed.")
            .await,
        CompletionGuardVerdict::Accept
    ));

    agent.goal_run_lease = None;
    agent.begin_inferred_completion_task("Report the review progress");
    agent.note_completion_action();
    assert!(matches!(
        agent
            .completion_guard_verdict("Three files remain unreviewed.")
            .await,
        CompletionGuardVerdict::Accept
    ));

    agent.goal.set("List the unreviewed files").await.unwrap();
    let lease = agent.goal.active_run_lease().await.unwrap();
    agent.goal.claim_completion(&lease).await.unwrap();
    agent.goal_run_lease = Some(lease);
    agent.begin_inferred_completion_task("List the unreviewed files");
    agent.note_completion_action();
    assert!(matches!(
        agent
            .completion_guard_verdict("Three files remain unreviewed.")
            .await,
        CompletionGuardVerdict::Accept
    ));
}

#[tokio::test]
async fn goal_retries_unconfirmed_verification_before_pausing() {
    use crate::agent::completion::{CompletionGuardVerdict, TaskCompletionContract};
    let fixture = TestFixture::new();
    let mut agent = goal_agent(&fixture, vec![]);
    agent.goal.set("Improve the interface").await.unwrap();
    let lease = agent.goal.active_run_lease().await.unwrap();
    agent.goal.claim_completion(&lease).await.unwrap();
    agent.goal_run_lease = Some(lease);
    agent.begin_completion_task(TaskCompletionContract::verification_action());
    agent.note_completion_action();
    for _ in 0..2 {
        assert!(matches!(
            agent.completion_guard_verdict("Work completed.").await,
            CompletionGuardVerdict::Continue { .. }
        ));
    }
    let CompletionGuardVerdict::Reject(failure) =
        agent.completion_guard_verdict("Work completed.").await
    else {
        panic!("repeated missing verification must stop without claiming success");
    };
    assert_eq!(
        failure.outcome,
        crate::agent::CompletionFailureOutcome::Unverified
    );
    assert_eq!(
        crate::goal::terminal_from_completion(
            crate::completion_report::CompletionStatus::Unverified,
            None
        )
        .0,
        GoalState::Paused
    );
}

#[tokio::test]
async fn goal_recovery_continues_with_progress_but_bounds_repeated_status() {
    use crate::agent::completion::CompletionGuardVerdict;
    use crate::completion_report::CompletionStatus;

    let fixture = TestFixture::new();
    let mut agent = goal_agent(&fixture, vec![]);
    agent.goal.set("Review all four files").await.unwrap();
    let lease = agent.goal.active_run_lease().await.unwrap();
    agent.goal.claim_completion(&lease).await.unwrap();
    agent.goal_run_lease = Some(lease.clone());
    agent.begin_inferred_completion_task("Review all four files");
    agent.note_completion_action();
    let partial = "The remaining files are unreviewed.";

    for _ in 0..4 {
        agent.note_goal_progress();
        assert!(matches!(
            agent.completion_guard_verdict(partial).await,
            CompletionGuardVerdict::Continue { .. }
        ));
    }
    for _ in 0..2 {
        assert!(matches!(
            agent.completion_guard_verdict(partial).await,
            CompletionGuardVerdict::Continue { .. }
        ));
    }
    let CompletionGuardVerdict::Reject(failure) = agent.completion_guard_verdict(partial).await
    else {
        panic!("stagnant goal must stop after the bounded recovery");
    };
    let trace = agent.completion_guard_trace().unwrap();
    assert_eq!(
        crate::goal::terminal_from_completion_guarded(CompletionStatus::Failed, None, Some(&trace)),
        (GoalState::Paused, Some(crate::goal::GOAL_STAGNATED.into()))
    );
    assert_eq!(
        crate::goal::terminal_from_completion_guarded(
            CompletionStatus::Blocked,
            None,
            Some(&trace)
        )
        .0,
        GoalState::Blocked
    );
    assert_eq!(
        crate::goal::terminal_from_completion_guarded(
            CompletionStatus::BudgetExhausted,
            Some(crate::run_budget::RunBudgetExhaustion::MaxTurns { limit: 1 }),
            Some(&trace),
        )
        .0,
        GoalState::BudgetLimited
    );
    let mut mixed = trace;
    mixed
        .attempts
        .last_mut()
        .unwrap()
        .gaps
        .push(crate::agent::CompletionGap::VerificationBlocked(
            "failed".into(),
        ));
    assert_eq!(
        crate::goal::terminal_from_completion_guarded(CompletionStatus::Failed, None, Some(&mixed))
            .0,
        GoalState::Blocked
    );
    agent
        .finish_goal_run(
            &lease,
            &Ok(AgentRunResult::Incomplete {
                output: failure.detail.clone(),
                failure,
            }),
        )
        .await
        .unwrap();
    let paused = agent.goal.snapshot().await.unwrap();
    assert_eq!(paused.state, GoalState::Paused);
    assert_eq!(paused.reason.as_deref(), Some(crate::goal::GOAL_STAGNATED));
    agent
        .goal
        .transition(&paused.id, GoalState::Active, None)
        .await
        .unwrap();
    assert_eq!(
        agent.goal.snapshot().await.unwrap().state,
        GoalState::Active
    );
}

#[tokio::test]
async fn surface_admission_owns_its_claim_and_never_adopts_a_later_goal() {
    use crate::goal::GoalAdmission;
    let fixture = TestFixture::new();
    let mut agent = goal_agent(
        &fixture,
        vec![
            StreamedResponse {
                content: "Hello.".into(),
                ..Default::default()
            },
            StreamedResponse {
                tool_calls: vec![test_tool_call(
                    "claim",
                    "goal_complete",
                    r#"{"evidence":"Answered the question"}"#,
                )],
                ..Default::default()
            },
            StreamedResponse {
                content: "Hello.".into(),
                ..Default::default()
            },
        ],
    );
    agent.goal.set("Say hello").await.unwrap();
    let input = UserInput::from_text("Hello");
    let result = agent
        .run_dispatch(
            CancellationToken::new().into(),
            Arc::new(StdoutSink),
            None,
            Some(&input),
            GoalAdmission::Surface(None),
        )
        .await
        .unwrap();
    assert!(matches!(result, AgentRunResult::Completed(_)));
    let lease = agent.goal.active_run_lease().await.unwrap();
    let result = agent
        .run_dispatch(
            CancellationToken::new().into(),
            Arc::new(StdoutSink),
            None,
            Some(&input),
            GoalAdmission::Surface(Some(lease.clone())),
        )
        .await
        .unwrap();
    assert!(matches!(result, AgentRunResult::Completed(_)));
    assert!(agent.goal.completion_claimed(&lease).await);
    assert!(agent.goal_run_lease.is_none());
    agent
        .goal
        .transition_for_run(&lease, GoalState::Complete, None)
        .await
        .unwrap();
    agent
        .goal
        .transition_for_run(&lease, GoalState::Blocked, None)
        .await
        .unwrap();
    assert_eq!(
        agent.goal.snapshot().await.unwrap().state,
        GoalState::Complete
    );
}

#[tokio::test]
async fn deferred_goal_finalization_leaves_the_surface_to_classify_the_result() {
    let fixture = TestFixture::new();
    let responses = (0..3)
        .map(|_| StreamedResponse {
            content: "I will implement the feature next.".into(),
            ..StreamedResponse::default()
        })
        .collect();
    let mut agent = goal_agent(&fixture, responses);
    agent
        .goal
        .set("Implement a tested authentication feature")
        .await
        .unwrap();
    let lease = agent.goal.active_run_lease().await;
    let result = agent
        .run_dispatch(
            CancellationToken::new().into(),
            Arc::new(StdoutSink),
            None,
            Some(&UserInput::from_text("Start")),
            crate::goal::GoalAdmission::Surface(lease),
        )
        .await
        .unwrap();
    assert!(matches!(result, AgentRunResult::Incomplete { .. }));
    assert_eq!(
        agent.goal.snapshot().await.unwrap().state,
        GoalState::Active
    );
}

#[tokio::test]
async fn goal_rejects_progress_only_completion_and_stops_after_bounded_retry() {
    let fixture = TestFixture::new();
    let responses = (0..3)
        .map(|_| StreamedResponse {
            content: "I will implement the feature next.".into(),
            ..StreamedResponse::default()
        })
        .collect();
    let mut agent = goal_agent(&fixture, responses);
    agent
        .goal
        .set("Implement a tested authentication feature")
        .await
        .unwrap();
    let result = agent
        .run("Start", CancellationToken::new(), Arc::new(StdoutSink))
        .await
        .unwrap();
    assert!(matches!(result, AgentRunResult::Incomplete { .. }));
    assert_eq!(
        agent.goal.snapshot().await.unwrap().state,
        GoalState::Blocked
    );
}

#[tokio::test]
async fn goal_budget_exhaustion_is_not_completion() {
    let fixture = TestFixture::new();
    let mut agent = goal_agent(
        &fixture,
        vec![StreamedResponse {
            content: "I will implement the feature next.".into(),
            ..StreamedResponse::default()
        }],
    );
    agent.goal.set("Implement a tested feature").await.unwrap();
    agent.set_run_max_turns(1);
    assert!(
        agent
            .run("Start", CancellationToken::new(), Arc::new(StdoutSink))
            .await
            .is_err()
    );
    assert_eq!(
        agent.goal.snapshot().await.unwrap().state,
        GoalState::BudgetLimited
    );
}

#[tokio::test]
async fn goal_note_is_reconstructed_after_compaction_and_provider_change() {
    let fixture = TestFixture::new();
    let mut agent = goal_agent(&fixture, vec![]);
    let objective = "Preserve every requirement, including the original acceptance criteria.";
    let record = agent.goal.set(objective).await.unwrap();
    agent.goal_run_lease = agent.goal.active_run_lease().await;
    agent.refresh_goal_context().await.unwrap();
    for index in 0..40 {
        agent.push_user_message_raw(&format!(
            "Old observation {index}: {}",
            "evidence ".repeat(100)
        ));
    }
    agent
        .compact_context(
            CompactionRequest::manual(false, CancellationToken::new())
                .with_summary_policy(crate::agent::CompactionSummaryPolicy::DeterministicOnly)
                .with_target_tokens(1),
        )
        .await
        .unwrap();
    // Preflight can replace working context between a turn's goal check
    // and its first request. The next payload must carry the full goal.
    let sink: SharedSink = Arc::new(StdoutSink);
    let schema = agent.active_tool_schema();
    let mut perf = PreflightPerfCapture::default();
    let prepared = agent
        .prepare_context_for_model(&schema, &sink, CancellationToken::new(), &mut perf)
        .await
        .unwrap();
    let notes = goal_instructions(&prepared);
    assert_eq!(notes.len(), 1);
    assert!(notes[0].contains(objective));
    agent.set_provider(
        MockProvider::empty(),
        128_000,
        PromptEstimator::default(),
        crate::agent::ActiveModelIdentity {
            provider_id: "openai-compatible".parse().unwrap(),
            model: "other-model".into(),
        },
    );
    assert!(agent.refresh_goal_context().await.unwrap());
    let text = agent
        .context_messages()
        .iter()
        .map(super::super::output::message_content_string)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(text.contains(objective));
    assert_eq!(agent.goal.snapshot().await.unwrap().id, record.id);
}

#[tokio::test]
async fn explicit_user_pause_wins_over_a_late_completion() {
    let fixture = TestFixture::new();
    let agent = goal_agent(&fixture, vec![]);
    let record = agent.goal.set("Ship it").await.unwrap();
    let lease = agent.goal.active_run_lease().await.unwrap();
    agent
        .goal
        .transition(&record.id, GoalState::Paused, Some("Paused by user."))
        .await
        .unwrap();
    agent
        .finish_goal_run(&lease, &Ok(AgentRunResult::Completed("done".into())))
        .await
        .unwrap();
    assert_eq!(
        agent.goal.snapshot().await.unwrap().state,
        GoalState::Paused
    );
}

#[tokio::test]
async fn late_wait_and_completion_cannot_override_pause_or_resume() {
    let fixture = TestFixture::new();
    let agent = goal_agent(&fixture, vec![]);
    let record = agent.goal.set("Ship it").await.unwrap();
    let old_run = agent.goal.active_run_lease().await.unwrap();
    agent
        .goal
        .transition(&record.id, GoalState::Paused, Some("Paused by user."))
        .await
        .unwrap();
    agent
        .finish_goal_run(
            &old_run,
            &Ok(AgentRunResult::Waiting(
                crate::agent::WaitReason::Subagents(vec!["sub-1".into()]),
            )),
        )
        .await
        .unwrap();
    assert_eq!(
        agent.goal.snapshot().await.unwrap().state,
        GoalState::Paused
    );
    agent
        .goal
        .transition(&record.id, GoalState::Active, None)
        .await
        .unwrap();
    agent
        .finish_goal_run(&old_run, &Ok(AgentRunResult::Completed("stale".into())))
        .await
        .unwrap();
    assert_eq!(
        agent.goal.snapshot().await.unwrap().state,
        GoalState::Active
    );
}
fn goal_claim(id: &str) -> StreamedResponse {
    StreamedResponse {
        tool_calls: vec![test_tool_call(
            id,
            "goal_complete",
            &format!(r#"{{"evidence":"Calculated the sum in {id}"}}"#),
        )],
        ..StreamedResponse::default()
    }
}

fn goal_answer() -> StreamedResponse {
    StreamedResponse {
        content: "Adding two pairs gives four.".into(),
        ..StreamedResponse::default()
    }
}

#[tokio::test]
async fn repeated_goal_claims_pause_for_a_missing_answer_and_can_resume() {
    use crate::output::ToolExecutionStatus::{Skipped, Succeeded};
    let fixture = TestFixture::new();
    let mut agent = goal_agent(
        &fixture,
        vec![
            goal_claim("first"),
            goal_claim("second"),
            goal_claim("third"),
            goal_claim("resumed"),
            goal_answer(),
        ],
    );
    let sink = Arc::new(CaptureSink::default());
    let goal = agent.goal.set("Explain 2 + 2").await.unwrap();
    let result = agent
        .run(&goal.objective, CancellationToken::new(), sink.clone())
        .await
        .unwrap();
    let AgentRunResult::Incomplete { failure, .. } = result else {
        panic!("Repeated claims must not substitute for the answer");
    };
    assert!(failure.detail.contains("final answer"), "{failure:?}");
    assert!(
        agent
            .completion_guard_trace()
            .unwrap()
            .stopped_on_unfinished_goal()
    );
    let finished = sink.tool_finishes();
    assert_eq!(
        finished.iter().map(|(_, _, s)| *s).collect::<Vec<_>>(),
        [Succeeded, Skipped, Skipped]
    );
    assert_eq!(
        agent.goal.snapshot().await.unwrap().state,
        GoalState::Paused
    );
    agent
        .goal
        .transition(&goal.id, GoalState::Active, None)
        .await
        .unwrap();
    let resumed = agent
        .run("Continue", CancellationToken::new(), sink)
        .await
        .unwrap();
    assert!(matches!(resumed, AgentRunResult::Completed(_)));
    assert_eq!(
        agent.goal.snapshot().await.unwrap().state,
        GoalState::Complete
    );
}

#[tokio::test]
async fn repeated_goal_claims_allow_an_answer_without_reexecuting_the_tool() {
    use crate::output::ToolExecutionStatus::{Skipped, Succeeded};
    let fixture = TestFixture::new();
    let provider = MockProvider::new(vec![
        Ok(goal_claim("first")),
        Ok(goal_claim("second")),
        Ok(goal_answer()),
    ]);
    let tools = provider.tool_names();
    let mut agent = Agent::new(
        Box::new(provider),
        empty_registry(),
        empty_registry(),
        fixture.read_tracker.clone(),
        String::new(),
        fixture.project_root.clone(),
    )
    .unwrap();
    let sink = Arc::new(CaptureSink::default());
    let goal = agent.goal.set("Explain 2 + 2").await.unwrap();
    let result = agent
        .run(&goal.objective, CancellationToken::new(), sink.clone())
        .await
        .unwrap();
    assert!(matches!(result, AgentRunResult::Completed(_)));
    let finished = sink.tool_finishes();
    assert_eq!(
        finished.iter().map(|(_, _, s)| *s).collect::<Vec<_>>(),
        [Succeeded, Skipped]
    );
    assert!(finished[1].1.contains("final answer"));
    assert_eq!(
        agent.goal.snapshot().await.unwrap().state,
        GoalState::Complete
    );
    let schemas = tools.lock().await;
    assert_eq!(schemas.len(), 3);
    assert!(
        schemas
            .iter()
            .all(|names| *names == schemas[0] && names.iter().any(|name| name == "goal_complete"))
    );
}
#[tokio::test]
async fn repeated_goal_claims_cannot_erase_a_denial() {
    use crate::agent::{CompletionFailureOutcome, CompletionGap};
    let fixture = TestFixture::new();
    let mut agent = goal_agent(&fixture, vec![]);
    agent.begin_inferred_completion_task("Inspect the changes");
    agent.note_completion_permission_denials(vec!["git diff".into()], Vec::new());
    let failure = agent.missing_goal_answer().await;
    assert_eq!(failure.outcome, CompletionFailureOutcome::Blocked);
    assert!(matches!(
        failure.gaps.first(),
        Some(CompletionGap::PermissionDenied(_))
    ));
    assert!(failure.gaps.contains(&CompletionGap::GoalAnswerMissing));
    assert!(agent.completion_guard_trace().unwrap().stopped_on_denial());
}

#[tokio::test]
async fn repeated_goal_claims_require_one_valid_standalone_call() {
    use crate::output::ToolExecutionStatus::{Failed, Skipped, Succeeded};
    let fixture = TestFixture::new();
    let mut pair = goal_claim("one");
    pair.tool_calls.extend(goal_claim("two").tool_calls);
    let invalid = StreamedResponse {
        tool_calls: vec![test_tool_call(
            "empty",
            "goal_complete",
            r#"{"evidence":" "}"#,
        )],
        ..StreamedResponse::default()
    };
    let mut agent = goal_agent(
        &fixture,
        vec![pair, invalid, goal_claim("valid"), goal_answer()],
    );
    let sink = Arc::new(CaptureSink::default());
    let goal = agent.goal.set("Explain 2 + 2").await.unwrap();
    let result = agent
        .run(&goal.objective, CancellationToken::new(), sink.clone())
        .await
        .unwrap();
    assert!(matches!(result, AgentRunResult::Completed(_)));
    assert_eq!(
        sink.tool_finishes()
            .iter()
            .map(|(_, _, s)| *s)
            .collect::<Vec<_>>(),
        [Skipped, Skipped, Failed, Succeeded]
    );
}

#[tokio::test]
async fn repeated_goal_claims_cannot_hide_a_failed_check() {
    use crate::agent::completion::{
        CompletionFailureOutcome, CompletionGap, TaskCompletionContract,
    };
    use crate::output::ToolExecutionStatus;
    let fixture = TestFixture::new();
    init_repo(&fixture.project_root);
    commit_file(
        &fixture.project_root,
        "Cargo.toml",
        "[workspace]\n",
        "baseline",
    );
    let mut agent = goal_agent(&fixture, vec![]);
    agent.begin_completion_task(TaskCompletionContract::verification_action());
    agent.note_completion_action();
    agent
        .record_verification_tool_result(
            &test_tool_call(
                "failed-test",
                "bash",
                r#"{"command":"cargo test --locked"}"#,
            ),
            &ToolOutput::Command {
                rendered: "test failed".into(),
                stdout: String::new(),
                stderr: "test failed".into(),
                exit_code: Some(1),
                timed_out: false,
                truncation: None,
            },
            ToolExecutionStatus::Failed,
        )
        .await;
    let failure = agent.missing_goal_answer().await;
    assert_eq!(failure.outcome, CompletionFailureOutcome::Blocked);
    assert!(matches!(
        failure.gaps.first(),
        Some(CompletionGap::VerificationBlocked(_))
    ));
    assert!(failure.gaps.contains(&CompletionGap::GoalAnswerMissing));
}
#[tokio::test]
async fn repeated_goal_claims_do_not_block_later_real_work() {
    use crate::output::ToolExecutionStatus::{Skipped, Succeeded};
    let fixture = TestFixture::new();
    std::fs::write(
        fixture.project_root.join("sum.txt"),
        "Two pairs of apples.\n",
    )
    .unwrap();
    let mut registry = ToolRegistry::new();
    registry.register(Arc::new(crate::tool::ReadTool::new(
        fixture.project_root.clone(),
        fixture.read_tracker.clone(),
    )));
    let registry = Arc::new(registry);
    let read = StreamedResponse {
        tool_calls: vec![test_tool_call("inspect", "read", r#"{"path":"sum.txt"}"#)],
        ..StreamedResponse::default()
    };
    let provider = MockProvider::new(vec![
        Ok(goal_claim("early")),
        Ok(goal_claim("duplicate")),
        Ok(read),
        Ok(goal_claim("checked")),
        Ok(goal_answer()),
    ]);
    let mut agent = Agent::new(
        Box::new(provider),
        registry.clone(),
        registry,
        fixture.read_tracker.clone(),
        String::new(),
        fixture.project_root.clone(),
    )
    .unwrap();
    let sink = Arc::new(CaptureSink::default());
    let goal = agent
        .goal
        .set("Review sum.txt and explain the sum")
        .await
        .unwrap();
    let result = agent
        .run(&goal.objective, CancellationToken::new(), sink.clone())
        .await
        .unwrap();
    assert!(matches!(result, AgentRunResult::Completed(_)));
    assert_eq!(
        sink.tool_finishes()
            .iter()
            .map(|(_, _, s)| *s)
            .collect::<Vec<_>>(),
        [Succeeded, Skipped, Succeeded, Succeeded]
    );
    assert_eq!(
        agent.goal.snapshot().await.unwrap().state,
        GoalState::Complete
    );
}

fn goal_instructions(messages: &[ChatCompletionRequestMessage]) -> Vec<String> {
    messages
        .iter()
        .map(super::super::output::message_content_string)
        .filter(|text| {
            text.starts_with("Harness note: Active session goal (")
                || text.starts_with("Harness note: The active goal is not complete (")
        })
        .collect()
}

fn goal_with_delegation(fixture: &TestFixture, provider: MockProvider) -> Agent {
    let custom =
        crate::resource::agent::shared_registry(crate::resource::agent::AgentRegistry::empty());
    let settings = crate::subagent::SharedBuiltinSubagentSettings::default();
    let runner = crate::tool::SubagentRunner::new(
        Arc::new(|_, _| panic!("A goal must not start a helper on its own")),
        empty_registry(),
        empty_registry(),
        fixture.read_tracker.clone(),
        Arc::new(crate::tool::ProjectInfoRuntime::new(None)),
        Arc::new(crate::subagent::SubagentRegistry::new()),
        fixture.project_root.clone(),
    );
    let mut registry = ToolRegistry::new();
    registry.register(Arc::new(crate::tool::AgentTool::new_with_settings(
        runner,
        custom.clone(),
        settings.clone(),
    )));
    registry.register(Arc::new(crate::tool::ReadTool::new(
        fixture.project_root.clone(),
        fixture.read_tracker.clone(),
    )));
    registry.register(Arc::new(crate::tool::WriteTool::new(
        fixture.project_root.clone(),
        fixture.read_tracker.clone(),
    )));
    registry.register(Arc::new(MockTool::new("question", "")));
    let registry = Arc::new(registry);
    let mut agent = Agent::builder(
        Box::new(provider),
        registry.clone(),
        registry,
        fixture.read_tracker.clone(),
        fixture.project_root.clone(),
    )
    .project_context_snapshot(crate::context::isolated_project_context_snapshot(
        &fixture.project_root,
    ))
    .custom_agents(custom)
    .builtin_subagent_settings(settings)
    .build()
    .unwrap();
    agent.refresh_agents_index();
    agent
}

#[tokio::test]
async fn goal_delegation_is_an_option_on_the_first_request_without_a_planning_turn() {
    let fixture = TestFixture::new();
    let provider = MockProvider::new(vec![
        Ok(goal_claim("direct")),
        Ok(goal_answer()),
        Ok(goal_answer()),
    ]);
    let requests = provider.requests();
    let names = provider.tool_names();
    let mut agent = goal_with_delegation(&fixture, provider);
    let objective = "Explain 2 + 2. Work solo.";
    agent.goal.set(objective).await.unwrap();
    for request in [objective, "Explain 2 + 2 again."] {
        let result = agent
            .run(request, CancellationToken::new(), Arc::new(StdoutSink))
            .await
            .unwrap();
        assert!(matches!(result, AgentRunResult::Completed(_)));
    }

    let names = names.lock().await;
    assert!(names[0].iter().any(|name| name == "agent"));
    assert!(!names[0].iter().any(|name| name == "question"));
    let wire = requests.lock().await;
    assert_eq!(wire.len(), 3);
    let notes = goal_instructions(&wire[0]);
    assert_eq!(notes.len(), 1);
    for marker in [
        objective,
        "work solo",
        "small, serial, overlapping",
        "substantial independent",
        "session limits",
        "foreground `agent` call",
        "`tasks`",
        "read-only",
        "`batch`",
        "disjoint `paths`",
        "worktrees",
        "user review",
        "pending merge",
        "refusal",
        "failed combined check",
    ] {
        assert!(notes[0].contains(marker), "{marker}: {notes:?}");
    }
    assert!(goal_instructions(&wire[2]).is_empty());
}

#[tokio::test]
async fn goal_delegation_tracks_the_available_tools_and_budget_across_resume() {
    use crate::run_budget::RunBudget;

    fn check(agent: &mut Agent, available: bool) {
        agent.ensure_goal_context();
        let notes = goal_instructions(&agent.outgoing_messages_for(&agent.messages));
        assert_eq!(notes.len(), 1);
        assert!(notes[0].contains("Compare the parser and renderer."));
        assert_eq!(notes[0].contains("foreground `agent` call"), available);
    }

    let fixture = TestFixture::new();
    let mut agent = goal_with_delegation(&fixture, MockProvider::new(vec![]));
    let record = agent
        .goal
        .set("Compare the parser and renderer.")
        .await
        .unwrap();
    agent.goal_run_lease = agent.goal.active_run_lease().await;
    let schema = agent.active_tool_schema();
    agent.set_run_tool_schema(Some(schema.clone()));
    check(&mut agent, true);
    let count = agent.messages.len();
    check(&mut agent, true);
    assert_eq!(agent.messages.len(), count);
    agent
        .goal
        .transition(&record.id, GoalState::Paused, None)
        .await
        .unwrap();
    assert!(goal_instructions(&agent.outgoing_messages_for(&agent.messages)).is_empty());
    agent
        .goal
        .transition(&record.id, GoalState::Active, None)
        .await
        .unwrap();
    agent.goal_run_lease = agent.goal.active_run_lease().await;
    for limit in [
        RunBudget {
            max_parallel_subagents: Some(1),
            ..Default::default()
        },
        RunBudget {
            max_session_billed_tokens: Some(1),
            ..Default::default()
        },
        RunBudget {
            max_session_cost_micros: Some(1),
            ..Default::default()
        },
        RunBudget {
            max_turns: Some(2),
            ..Default::default()
        },
        RunBudget {
            max_session_turns: Some(2),
            ..Default::default()
        },
    ] {
        agent.set_run_budget(limit);
        check(&mut agent, false);
    }
    agent.set_run_budget(RunBudget::default());
    agent.set_run_tool_schema(Some(agent.tool_schema_for_registry(&empty_registry())));
    check(&mut agent, false);
    agent.set_run_tool_schema(Some(schema));
    check(&mut agent, true);
    agent.set_mode(AgentMode::Planning);
    check(&mut agent, false);
    agent.set_mode(AgentMode::Coding);
    for spec in crate::tool::builtin_agents() {
        agent.builtin_subagent_settings_handle().upsert(
            spec.id,
            crate::subagent::BuiltinSubagentSettings {
                enabled: false,
                ..Default::default()
            },
        );
    }
    agent.refresh_agents_index();
    check(&mut agent, false);
    agent.tool_registry = mock_registry(&["agent"]);
    agent.project_context.as_mut().unwrap().agents_index = "## Subagents\n- helper".into();
    check(&mut agent, false);
}

#[tokio::test]
async fn goal_delegated_writer_requires_delivery_after_a_refused_call() {
    use crate::agent::CompletionGap;

    let delegated = "Explain parser.md. Also have a writer record the label in results.md.";
    for (objective, scoped, fallback, expected) in [
        (delegated, true, None, GoalState::Blocked),
        (delegated, false, None, GoalState::Blocked),
        (delegated, true, Some("results.md"), GoalState::Complete),
        (
            "Review parser.md. Read only. Have a reviewer record observations.",
            true,
            None,
            GoalState::Complete,
        ),
    ] {
        let fixture = TestFixture::new();
        fixture.create_file("parser.md", "SILVER-037");
        let mut writer =
            serde_json::json!({"id":"label","agent":"batch","prompt":"Write results.md"});
        if scoped {
            writer["paths"] = serde_json::json!(["results.md"]);
        }
        let tasks = serde_json::json!({"tasks":[
            writer, {"id":"check","agent":"explore","prompt":"Check parser.md"}
        ]});
        let action = |id, name, args: &str| {
            Ok(StreamedResponse {
                tool_calls: vec![test_tool_call(id, name, args)],
                ..Default::default()
            })
        };
        let mut turns = vec![
            action("inspect", "read", r#"{"path":"parser.md"}"#),
            action("refused", "agent", &tasks.to_string()),
        ];
        if let Some(path) = fallback {
            let args = serde_json::json!({"path":path,"content":"SILVER-037"});
            turns.push(action("deliver", "write", &args.to_string()));
        }
        turns.push(action(
            "claim",
            "goal_complete",
            r#"{"evidence":"All steps completed."}"#,
        ));
        turns.push(Ok(StreamedResponse {
            content: "The parser label is SILVER-037.".into(),
            ..Default::default()
        }));
        let provider = MockProvider::new(turns);
        let wire = provider.requests();
        let mut agent = goal_with_delegation(&fixture, provider);
        agent.goal.set(objective).await.unwrap();
        let result = agent
            .run(objective, CancellationToken::new(), Arc::new(StdoutSink))
            .await
            .unwrap();
        assert!(wire.lock().await[2].iter().any(|message| {
            super::super::output::message_content_string(message)
                .contains("Only the user starts 'batch'")
        }));
        assert_eq!(
            agent.goal.snapshot().await.unwrap().state,
            expected,
            "{result:?}"
        );
        if expected == GoalState::Blocked {
            let AgentRunResult::Incomplete { failure, .. } = result else {
                panic!("{result:?}");
            };
            assert!(
                failure
                    .gaps
                    .contains(&CompletionGap::WorkspaceMutationMissing)
            );
        } else {
            assert!(matches!(result, AgentRunResult::Completed(_)));
        }
        assert_eq!(
            std::fs::read_to_string(fixture.project_root.join("results.md"))
                .ok()
                .as_deref(),
            fallback.map(|_| "SILVER-037")
        );
    }
}

#[tokio::test]
async fn goal_delegated_writer_distinguishes_changes_from_explanations() {
    let fixture = TestFixture::new();
    for (objective, required) in [
        ("Please ask a writer to update parser.md.", true),
        ("Have an agent fix parser.md.", true),
        ("Have a reviewer record observations.", false),
        ("Have a look at how they write parser.md.", false),
        ("Explain how to have a writer record the result.", false),
        ("Do not have a writer edit parser.md.", false),
        ("If necessary, have a writer fix parser.md.", false),
        ("Have a writer change nothing.", false),
        ("Explain `have a writer edit parser.md`.", false),
        ("Have a writer review parser.md.", false),
        ("No edits. Have a writer record the label in chat.", false),
    ] {
        let mut agent = goal_agent(&fixture, vec![]);
        agent.goal.set(objective).await.unwrap();
        agent.goal_run_lease = agent.goal.active_run_lease().await;
        agent.begin_inferred_completion_task(objective);
        agent.note_completion_action();
        let guard = agent.missing_goal_answer().await;
        assert_eq!(
            guard
                .gaps
                .contains(&crate::agent::CompletionGap::WorkspaceMutationMissing),
            required,
            "{objective}: {guard:?}",
        );
        assert!(
            !Agent::prompt_authorizes_background_work(objective),
            "{objective}"
        );
    }
}

#[tokio::test]
async fn goal_delegation_waits_for_captured_results_across_resume() {
    use crate::agent::CompletionGap;
    use crate::storage::test_utils::TestStorage;
    use crate::storage::{
        NewRecoveryPoint, NewSubagentCheckout, RecoveryId, RecoveryState, SetupState,
    };

    let fixture = TestFixture::new();
    let db = TestStorage::new().await;
    let session = db.start_session().await;
    let other = db.start_session().await;
    let draft = goal_agent(&fixture, vec![]);
    let goal = draft.goal.set("Explain the parser.").await.unwrap();
    let id = RecoveryId::parse("goal-write").unwrap();
    let other_id = RecoveryId::parse("other-write").unwrap();
    let folder = fixture.project_root.join("unused-test-checkout");
    for (point, owner) in [(&id, session), (&other_id, other)] {
        db.storage
            .insert_subagent_checkout(
                NewRecoveryPoint {
                    id: point,
                    project_path: &fixture.project_root,
                    repository_path: &fixture.project_root,
                    worktree_path: &folder,
                    baseline_ref: "test-base",
                    source_index_tree: "test-source",
                },
                NewSubagentCheckout {
                    session_id: owner,
                    batch_id: "tool-call",
                    task_id: "writer",
                    agent: "fixture-writer",
                    needs: &[],
                    setup: SetupState::None,
                },
            )
            .await
            .unwrap();
        db.storage
            .mark_recovery_ready(point, "test-result")
            .await
            .unwrap();
    }

    draft
        .goal
        .transition(&goal.id, GoalState::Paused, None)
        .await
        .unwrap();
    draft
        .goal
        .transition(&goal.id, GoalState::Active, None)
        .await
        .unwrap();
    let mut resumed = goal_agent(&fixture, vec![]);
    resumed.goal = draft.goal.clone();
    resumed.set_execution_lane(ExecutionLane::parent(session.to_string()));
    resumed.enable_session_checkpoints(db.storage.clone());
    resumed.goal_run_lease = resumed.goal.active_run_lease().await;

    let pending = CompletionGap::ReviewBlocked("merge_pending".into());
    let failure = resumed.missing_goal_answer().await;
    assert!(failure.gaps.contains(&pending), "{failure:?}");

    db.storage
        .mark_recovery_state(&id, RecoveryState::Merged, None, None, true)
        .await
        .unwrap();
    let failure = resumed.missing_goal_answer().await;
    assert!(!failure.gaps.contains(&pending), "{failure:?}");
}

#[tokio::test]
async fn goal_delegation_keeps_separate_results_open_without_storage() {
    use crate::agent::CompletionGap;

    let fixture = TestFixture::new();
    let mut agent = goal_agent(&fixture, vec![]);
    agent.goal.set("Fix the parser.").await.unwrap();
    agent.goal_run_lease = agent.goal.active_run_lease().await;
    agent.begin_inferred_completion_task("Fix the parser.");
    agent.note_completion_changes_await_merge();
    let failure = agent.missing_goal_answer().await;
    assert!(
        failure
            .gaps
            .contains(&CompletionGap::ReviewBlocked("merge_pending".into())),
        "{failure:?}"
    );
}

#[tokio::test]
async fn goal_context_retires_both_the_objective_and_its_recovery_note() {
    let fixture = TestFixture::new();
    let provider = MockProvider::new(vec![
        Ok(goal_answer()),
        Ok(goal_claim("finished")),
        Ok(goal_answer()),
        Ok(goal_answer()),
    ]);
    let requests = provider.requests();
    let mut agent = Agent::new(
        Box::new(provider),
        empty_registry(),
        empty_registry(),
        fixture.read_tracker.clone(),
        String::new(),
        fixture.project_root.clone(),
    )
    .unwrap();
    agent.goal.set("Explain 2 + 2.").await.unwrap();
    agent
        .run(
            "Start working on the current goal.",
            CancellationToken::new(),
            Arc::new(StdoutSink),
        )
        .await
        .unwrap();
    assert_eq!(
        agent.goal.snapshot().await.unwrap().state,
        GoalState::Complete
    );
    let ids = agent.message_ids.clone();
    agent
        .run(
            "Explain the color blue.",
            CancellationToken::new(),
            Arc::new(StdoutSink),
        )
        .await
        .unwrap();
    assert!(agent.message_ids.starts_with(&ids));
    let wire = requests.lock().await;
    assert_eq!(wire.len(), 4);
    assert_eq!(goal_instructions(&wire[0]).len(), 1);
    assert_eq!(goal_instructions(&wire[1]).len(), 2);
    assert!(goal_instructions(&wire[3]).is_empty());
    assert!(wire[3].iter().any(|message| matches!(message, ChatCompletionRequestMessage::Tool(row) if row.tool_call_id == "finished")));
}

#[tokio::test]
async fn goal_context_tracks_pauses_replacement_and_clear_without_editing_history() {
    let fixture = TestFixture::new();
    let mut agent = goal_agent(&fixture, vec![]);
    let goal = agent.goal.set("Explain the OLD_OBJECTIVE.").await.unwrap();
    agent.goal_run_lease = agent.goal.active_run_lease().await;
    assert!(agent.refresh_goal_context().await.unwrap());
    let prefix = agent.messages.clone();
    agent
        .goal
        .transition(&goal.id, GoalState::Paused, None)
        .await
        .unwrap();
    agent.goal_run_lease = None;
    assert!(agent.refresh_goal_context().await.unwrap());
    assert!(goal_instructions(&agent.outgoing_messages_for(&agent.messages)).is_empty());
    agent
        .goal
        .transition(&goal.id, GoalState::Active, None)
        .await
        .unwrap();
    agent.goal_run_lease = agent.goal.active_run_lease().await;
    for _ in 0..2 {
        assert!(agent.refresh_goal_context().await.unwrap());
        assert_eq!(
            goal_instructions(&agent.outgoing_messages_for(&agent.messages)).len(),
            1
        );
    }
    let next = agent.goal.set("Explain the NEXT_OBJECTIVE.").await.unwrap();
    agent.goal_run_lease = agent.goal.active_run_lease().await;
    assert!(agent.refresh_goal_context().await.unwrap());
    let instructions = goal_instructions(&agent.outgoing_messages_for(&agent.messages));
    assert_eq!(instructions.len(), 1);
    assert!(instructions[0].contains(&next.objective));
    agent.goal.clear().await.unwrap();
    agent.goal_run_lease = None;
    assert!(agent.refresh_goal_context().await.unwrap());
    assert!(goal_instructions(&agent.outgoing_messages_for(&agent.messages)).is_empty());
    assert_eq!(
        serde_json::to_value(&agent.messages[..prefix.len()]).unwrap(),
        serde_json::to_value(prefix).unwrap()
    );
}

#[tokio::test]
async fn goal_context_preserves_the_full_objective_in_smol() {
    let fixture = TestFixture::new();
    let mut agent = goal_agent(&fixture, vec![]);
    let objective = format!(
        "Start here. {}Keep the last requirement.",
        "The long part of the task. ".repeat(80)
    );
    agent.goal.set(&objective).await.unwrap();
    agent.goal_run_lease = agent.goal.active_run_lease().await;
    assert!(agent.refresh_goal_context().await.unwrap());
    for i in 0..80 {
        agent.push_user_message_raw(&format!("Observation {i}"));
    }
    assert!(agent.set_work_mode(crate::work_mode::WorkMode::Smol));
    let notes = goal_instructions(&agent.outgoing_messages_for(&agent.messages));
    assert_eq!(notes.len(), 1);
    assert!(notes[0].contains(&objective));
}

#[tokio::test]
async fn goal_context_recovers_a_dropped_row_only_once() {
    let fixture = TestFixture::new();
    let mut agent = goal_agent(&fixture, vec![]);
    let goal = agent
        .goal
        .set("Explain why the project exists.")
        .await
        .unwrap();
    agent.goal_run_lease = agent.goal.active_run_lease().await;
    assert!(agent.refresh_goal_context().await.unwrap());
    let saved_id = agent.message_ids.last().unwrap().clone();
    agent.context_controls.insert(
        saved_id.clone(),
        crate::context_view::ContextControlState {
            drop_next_turn: true,
            ..Default::default()
        },
    );
    assert!(agent.refresh_goal_context().await.unwrap());
    let count = agent.messages.len();
    agent.context_controls.remove(&saved_id);
    assert!(agent.refresh_goal_context().await.unwrap());
    assert_eq!(agent.messages.len(), count);
    let notes = goal_instructions(&agent.outgoing_messages_for(&agent.messages));
    assert_eq!(notes.len(), 1);
    assert!(notes[0].contains(&goal.objective));
}

#[tokio::test]
async fn goal_context_replays_old_user_text_without_mistaking_it_for_admission() {
    let fixture = TestFixture::new();
    let mut agent = goal_agent(&fixture, vec![]);
    agent.goal.set("Explain the old task.").await.unwrap();
    agent.goal_run_lease = agent.goal.active_run_lease().await;
    agent.refresh_goal_context().await.unwrap();
    let old = goal_instructions(&agent.messages).pop().unwrap();
    // Exactly the same bytes could be a paste or an old unnamed launch.
    let mut restored = goal_agent(&fixture, vec![]);
    restored
        .restore_text_history(&[
            ("user".into(), old.clone()),
            ("user".into(), "Unrelated question".into()),
        ])
        .await
        .unwrap();
    for _ in 0..2 {
        assert!(restored.refresh_goal_context().await.unwrap());
    }
    let wire = restored.outgoing_messages_for(&restored.messages);
    assert_eq!(goal_instructions(&wire), std::slice::from_ref(&old));
    assert_eq!(
        wire.iter()
            .filter(|m| super::super::output::message_content_string(m)
                .contains("goal is no longer active"))
            .count(),
        1
    );
    restored.goal = agent.goal.clone();
    restored.goal_run_lease = restored.goal.active_run_lease().await;
    restored.refresh_goal_context().await.unwrap();
    let wire = restored.outgoing_messages_for(&restored.messages);
    assert_eq!(goal_instructions(&wire), [old.clone(), old]);
    assert!(
        matches!(wire.last(),Some(ChatCompletionRequestMessage::User(user)) if user.name.as_deref()==Some("bonsai_goal"))
    );
    assert!(!wire.iter().any(|m| {
        super::super::output::message_content_string(m).contains("goal is no longer active")
    }));
}
