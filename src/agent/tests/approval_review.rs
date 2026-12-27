use super::*;
use crate::approval_review::test_utils::{ALLOW, ASK, Script, reviewer};
use crate::interaction::{
    InteractionOutcome, InteractionRequest, InteractionService, PermissionDecision,
};

fn paid(tool_calls: Vec<crate::provider::ToolCall>) -> StreamedResponse {
    StreamedResponse {
        content: if tool_calls.is_empty() {
            "Done.".to_owned()
        } else {
            String::new()
        },
        tool_calls,
        terminal: crate::provider::StreamTerminal::Completed(crate::provider::FinishReason::Stop),
        usage: Some(crate::provider::TokenUsage {
            prompt_tokens: 1_000,
            completion_tokens: 100,
            input_cache: None,
        }),
        ..StreamedResponse::default()
    }
}

/// An agent that writes one file at `ask` and then stops.
fn writing_agent(
    fixture: &TestFixture,
    script: Script,
) -> (
    Agent,
    Arc<InteractionService>,
    mpsc::UnboundedReceiver<InteractionRequest>,
) {
    let (interaction, prompts) = InteractionService::new();
    let interaction = Arc::new(interaction);
    let yolo_mode = crate::yolo::YoloMode::with_level(crate::tool::ApprovalLevel::Ask);
    let policy = crate::tool::ActionPolicy::with_ledger(
        crate::permissions::PermissionManager::memory_only(),
        interaction.clone(),
        yolo_mode.clone(),
        crate::tool::AuthorizationLedger::disabled().with_reviewer(Some(reviewer(script).0)),
    );
    let mut registry = ToolRegistry::new();
    registry.register(Arc::new(crate::tool::WriteTool::with_hooks_and_locks(
        fixture.project_root.clone(),
        fixture.read_tracker.clone(),
        yolo_mode,
        Arc::new(crate::hooks::HookEngine::disabled()),
        crate::tool::WorkspaceLockContext::disabled(fixture.project_root.clone()),
        policy,
    )));
    let arguments = serde_json::json!({"path": "notes.txt", "content": "a reminder"}).to_string();
    let agent = Agent::new(
        Box::new(MockProvider::new(vec![
            Ok(paid(vec![test_tool_call("first", "write", &arguments)])),
            Ok(paid(vec![])),
        ])),
        Arc::new(registry),
        empty_registry(),
        fixture.read_tracker.clone(),
        String::new(),
        fixture.project_root.clone(),
    )
    .unwrap();
    (agent, interaction, prompts)
}

async fn run(agent: &mut Agent) {
    agent
        .run(
            "Create notes.txt containing a reminder.",
            CancellationToken::new(),
            Arc::new(StdoutSink),
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn an_allowed_request_runs_unasked_and_its_usage_is_in_the_cost_report() {
    let fixture = TestFixture::new();
    let (mut agent, _interaction, mut prompts) = writing_agent(&fixture, Script::Reply(ALLOW));

    run(&mut agent).await;

    assert!(prompts.try_recv().is_err(), "the user was not asked");
    assert!(fixture.project_root.join("notes.txt").exists());
    let report = agent.cost_report_text();
    assert!(
        report.contains("approval reviewer 1 call | ↑400 ↓20 | $0.000420 in the totals above"),
        "{report}"
    );
    assert!(!report.contains("unknown cost"), "{report}");
    assert!(report.starts_with("Usage: session"), "{report}");
    // The session counts it once: two turns of the agent and one review.
    let turns = &agent.usage.usage_turns;
    assert_eq!(turns.len(), 3);
    let tokens: u64 = turns.iter().filter_map(|turn| turn.prompt_tokens).sum();
    assert_eq!(tokens, 2_400);
    assert_eq!(agent.usage.totals().prompt_tokens, 2_400);
}

#[tokio::test]
async fn a_review_without_a_price_keeps_its_tokens_but_has_no_dollar_amount() {
    let fixture = TestFixture::new();
    let (mut agent, _interaction, _prompts) = writing_agent(&fixture, Script::Reply(ALLOW));
    run(&mut agent).await;
    let turns = Arc::make_mut(&mut agent.usage.usage_turns);
    let review = turns
        .iter_mut()
        .find(|turn| turn.lane_id == crate::agent::SideCallUsage::REVIEWER_LANE)
        .unwrap();
    review.turn_cost_micros = None;
    let report = agent.cost_report_text();
    assert!(
        report.contains("approval reviewer 1 call | ↑400 ↓20 | cost n/a"),
        "{report}"
    );

    // A genuinely free review is priced at zero, even when another has no price.
    let turns = Arc::make_mut(&mut agent.usage.usage_turns);
    let mut free = turns
        .iter()
        .find(|turn| turn.lane_id == crate::agent::SideCallUsage::REVIEWER_LANE)
        .unwrap()
        .clone();
    free.turn_cost_micros = Some(0);
    turns.push(free);
    let report = agent.cost_report_text();
    assert!(
        report.contains(
            "approval reviewer 2 calls | ↑800 ↓40 | $0 in the totals above | 1 with unknown cost"
        ),
        "{report}"
    );
}

#[tokio::test]
async fn a_failed_review_asks_the_user_and_its_cost_is_unknown() {
    for (script, unknown) in [(Script::Reply(ASK), false), (Script::Fail, true)] {
        let fixture = TestFixture::new();
        let (mut agent, interaction, mut prompts) = writing_agent(&fixture, script);
        let answer = tokio::spawn(async move {
            let Some(InteractionRequest::Permission {
                request_id,
                command,
                ..
            }) = prompts.recv().await
            else {
                panic!("the user must be asked");
            };
            interaction
                .respond(
                    request_id,
                    InteractionOutcome::Permission(PermissionDecision::Deny),
                )
                .await
                .unwrap();
            command
        });

        run(&mut agent).await;

        let prompt = answer.await.unwrap();
        let (request, diff) = prompt.split_once("\n\n[Diff preview]").unwrap();
        assert!(
            request.contains("\nNeeds approval · approval reviewer · mock-judge · "),
            "{request}"
        );
        assert!(diff.contains("+a reminder"));
        assert!(!fixture.project_root.join("notes.txt").exists());
        let report = agent.cost_report_text();
        assert!(report.contains("approval reviewer 1 call"), "{report}");
        assert_eq!(
            report.contains("approval reviewer 1 call | ↑n/a ↓n/a | cost n/a"),
            unknown,
            "{report}"
        );
    }
}
