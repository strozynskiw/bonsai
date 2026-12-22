use super::*;
use crate::run_budget::{RunBudget, RunBudgetExhaustion};

fn priced() -> PromptEstimator {
    PromptEstimator::for_tests(
        "test",
        TokenCounterKind::Heuristic,
        Some(ModelPricing::new(2_000_000, 2_000_000)),
    )
}

struct Metered {
    gate: Option<Arc<Barrier>>,
    calls: Arc<StdMutex<Vec<usize>>>,
    charges: [u32; 3],
}

#[async_trait]
impl crate::provider::test_utils::ScriptedProvider for Metered {
    async fn stream(
        &self,
        messages: &[ChatCompletionRequestMessage],
        _: &[ChatCompletionTool],
        _: CancellationToken,
        _: SharedSink,
    ) -> crate::provider::ProviderResult<StreamedResponse> {
        let prompt = format!("{messages:?}");
        let scope = ["alpha", "beta", "gamma"]
            .iter()
            .position(|name| prompt.contains(&format!("{name}-scope")))
            .unwrap();
        let first = !messages
            .iter()
            .any(|m| matches!(m, ChatCompletionRequestMessage::Tool(_)));
        self.calls.lock().unwrap().push(scope);
        if first
            && scope < 2
            && let Some(gate) = &self.gate
        {
            gate.wait().await;
        }
        let probe = first && scope != 1;
        Ok(StreamedResponse {
            content: if probe {
                String::new()
            } else {
                format!("result-{scope}")
            },
            tool_calls: if probe {
                vec![test_tool_call("probe", "missing_probe", "{}")]
            } else {
                vec![]
            },
            terminal: StreamTerminal::Completed(FinishReason::Stop),
            usage: Some(TokenUsage {
                prompt_tokens: if first { self.charges[scope] } else { 1 },
                ..Default::default()
            }),
            ..Default::default()
        })
    }
}

async fn inspect(
    budget: RunBudget,
    charges: [u32; 3],
    gate: Option<Arc<Barrier>>,
) -> (Agent, Vec<usize>, anyhow::Result<AgentRunResult>) {
    let fixture = TestFixture::new();
    let calls = Arc::new(StdMutex::new(Vec::new()));
    let recorded = calls.clone();
    let mut agent = parent_with(
        &fixture,
        &["alpha", "beta", "gamma"],
        Arc::new(move |_, _| {
            let provider = Metered {
                gate: gate.clone(),
                calls: recorded.clone(),
                charges,
            };
            Box::pin(async move {
                SubagentProviderConfig::new(Box::new(provider), 128_000, priced(), "test".into())
            })
        }),
    );
    agent.set_prompt_estimator(priced());
    agent.set_run_budget(budget);
    let outcome = tokio::time::timeout(
        Duration::from_secs(10),
        agent.run(
            "Inspect three scopes",
            CancellationToken::new(),
            Arc::new(CompletionSink::default()),
        ),
    )
    .await
    .expect("first two children must overlap");
    let calls = calls.lock().unwrap().clone();
    assert!(!agent.has_active_subagent_runs());
    (agent, calls, outcome)
}

#[tokio::test]
async fn capped_children_overlap_and_return_unused_allowances_to_next_wave() {
    // Parent spends 8. Each sibling gets 10. Alpha hits its limit after
    // one call and beta returns 9, enough for both of gamma's requests.
    for budget in [
        RunBudget {
            max_session_billed_tokens: Some(28),
            ..Default::default()
        },
        RunBudget {
            max_session_cost_micros: Some(56),
            ..Default::default()
        },
    ] {
        let (agent, calls, result) = inspect(
            RunBudget {
                max_parallel_subagents: Some(2),
                max_tool_seconds: Some(5),
                ..budget
            },
            [10, 1, 8],
            Some(Arc::new(Barrier::new(2))),
        )
        .await;
        assert_eq!(calls, [0, 1, 2, 2]);
        let messages = replies(&agent);
        assert_eq!(
            messages.iter().map(|m| m.0).collect::<Vec<_>>(),
            ["alpha", "beta", "gamma"]
        );
        assert!(messages[0].1.contains("budget"), "{messages:?}");
        assert!(messages[1].1.contains("result-1"));
        assert!(messages[2].1.contains("result-2"));
        assert_eq!(agent.usage.exact_session_billed_tokens(), Some(28));
        assert_eq!(agent.usage.exact_session_cost_micros(), Some(56));
        assert!(result.unwrap_err().is::<RunBudgetExhaustion>());
    }
}

#[tokio::test]
async fn aggregate_overrun_blocks_sibling_retry_and_queued_child() {
    // Beta's single oversized response uses the whole wave's remaining
    // capacity. Alpha still has a personal allowance after its first call.
    let (agent, calls, outcome) = inspect(
        RunBudget {
            max_parallel_subagents: Some(2),
            max_session_billed_tokens: Some(28),
            ..Default::default()
        },
        [1, 20, 1],
        Some(Arc::new(Barrier::new(2))),
    )
    .await;
    assert_eq!(calls, [0, 1]);
    assert_eq!(agent.usage.exact_session_billed_tokens(), Some(29));
    assert_eq!(replies(&agent).len(), 3);
    assert!(outcome.unwrap_err().is::<RunBudgetExhaustion>());
}

#[tokio::test]
async fn zero_shares_never_reach_a_provider() {
    let (agent, calls, outcome) = inspect(
        RunBudget {
            max_session_billed_tokens: Some(9),
            ..Default::default()
        },
        [1, 1, 1],
        None,
    )
    .await;
    assert_eq!(calls, [0]);
    assert_eq!(agent.usage.exact_session_billed_tokens(), Some(9));
    assert_eq!(replies(&agent).len(), 3);
    assert!(outcome.unwrap_err().is::<RunBudgetExhaustion>());
}

#[tokio::test]
async fn generous_limits_admit_all_children_and_parent_synthesis() {
    let (agent, calls, outcome) = inspect(
        RunBudget {
            max_session_billed_tokens: Some(100_000),
            max_session_cost_micros: Some(500_000),
            ..Default::default()
        },
        [10, 1, 8],
        Some(Arc::new(Barrier::new(2))),
    )
    .await;
    assert_eq!(calls.len(), 5);
    assert!(matches!(outcome.unwrap(), AgentRunResult::Completed(_)));
    assert_eq!(replies(&agent).len(), 3);
}
