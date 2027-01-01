use super::*;
use crate::agent::side_question::{
    MAX_QUESTION_CHARS, SideQuestionError, SideQuestions, save_usage,
};
use crate::provider::test_utils::ScriptedProvider;
use crate::provider::{PromptEstimator, ProviderResult, ReasoningSelection, TokenUsage};

fn reply(text: &str) -> StreamedResponse {
    StreamedResponse {
        content: text.to_owned(),
        terminal: crate::provider::StreamTerminal::Completed(crate::provider::FinishReason::Stop),
        usage: Some(TokenUsage {
            prompt_tokens: 1_000,
            completion_tokens: 100,
            input_cache: None,
        }),
        ..StreamedResponse::default()
    }
}

/// Side questions that `provider` answers at $1 per million tokens.
fn connected(provider: &MockProvider) -> SideQuestions {
    let provider = provider.clone();
    SideQuestions::new(move || {
        let provider = provider.clone();
        Box::pin(async move {
            crate::tool::SubagentProviderConfig::new(
                Box::new(provider),
                128_000,
                PromptEstimator::for_tests(
                    "mock",
                    TokenCounterKind::Heuristic,
                    Some(ModelPricing::new(1_000_000, 1_000_000)),
                ),
                "mock".to_owned(),
            )
            .with_active_model_identity("mock", "mock")
        })
    })
}

fn agent(provider: impl Provider + 'static, side: &MockProvider) -> Agent {
    let fixture = TestFixture::new();
    let mut registry = ToolRegistry::new();
    registry.register(Arc::new(crate::tool::ReadTool::new(
        fixture.project_root.clone(),
        fixture.read_tracker.clone(),
    )));
    let mut agent = Agent::new(
        Box::new(provider),
        Arc::new(registry),
        empty_registry(),
        fixture.read_tracker.clone(),
        String::new(),
        fixture.project_root.clone(),
    )
    .unwrap();
    agent.set_side_questions(connected(side));
    agent
}

async fn run(agent: &Mutex<Agent>, text: &str) {
    agent
        .lock()
        .await
        .run(text, CancellationToken::new(), Arc::new(StdoutSink))
        .await
        .unwrap();
}

async fn ask(agent: &Mutex<Agent>, question: &str) -> Result<String, SideQuestionError> {
    let side = agent.lock().await.side_questions();
    side.ask(agent, question, CancellationToken::new()).await
}

fn wire(requests: &[Vec<ChatCompletionRequestMessage>]) -> String {
    serde_json::to_string(requests).unwrap()
}

#[tokio::test]
async fn a_side_question_sees_the_conversation_and_leaves_no_trace_in_it() {
    let mut requests = Vec::new();
    for with_question in [false, true] {
        let main = MockProvider::new(vec![Ok(reply("The port is 4096.")), Ok(reply("Done."))]);
        let side = MockProvider::new(vec![Ok(reply(" It is \u{1b}[31m4096. "))]);
        let agent = Mutex::new(agent(main.clone(), &side));
        run(&agent, "Which port does the server use?").await;
        if with_question {
            let before = agent.lock().await.messages.clone();
            assert_eq!(
                ask(&agent, " Which port again? ").await.unwrap(),
                "It is 4096."
            );
            assert_eq!(agent.lock().await.messages, before);

            let asked = side.requests();
            let asked = asked.lock().await;
            let text = wire(&asked);
            assert!(text.contains("The port is 4096."), "{text}");
            let last = serde_json::to_string(asked[0].last().unwrap()).unwrap();
            assert!(last.contains("Side question: Which port again?"), "{last}");
            // The same tools and cache route keep the provider's cache warm.
            assert_eq!(side.tool_names().lock().await[0], ["read"]);
            let main_key = agent.lock().await.conversation_cache_key.clone();
            assert_eq!(side.conversation_cache_keys().lock().unwrap()[0], main_key);
        }
        run(&agent, "Now stop.").await;
        requests.push(wire(&main.requests().lock().await));
    }
    assert_eq!(requests[0], requests[1]);
    assert!(!requests[1].contains("port again"));
}

/// Waits inside its first answer until the test lets it continue.
struct PausedProvider {
    inner: MockProvider,
    sent: Arc<tokio::sync::Notify>,
    resume: Arc<tokio::sync::Notify>,
}

#[async_trait]
impl ScriptedProvider for PausedProvider {
    async fn stream(
        &self,
        messages: &[ChatCompletionRequestMessage],
        tools: &[ChatCompletionTool],
        token: CancellationToken,
        sink: SharedSink,
    ) -> ProviderResult<StreamedResponse> {
        self.sent.notify_one();
        self.resume.notified().await;
        self.inner.chat_stream(messages, tools, token, sink).await
    }
}

#[tokio::test]
async fn a_side_question_is_answered_while_the_agent_works() {
    let side = MockProvider::new(vec![Ok(reply("You asked for a long task."))]);
    let main = MockProvider::new(vec![Ok(reply("Finished."))]);
    let (sent, resume) = (Arc::default(), Arc::default());
    let paused = PausedProvider {
        inner: main.clone(),
        sent: Arc::clone(&sent),
        resume: Arc::clone(&resume),
    };
    let agent = Mutex::new(agent(paused, &side));
    let questions = agent.lock().await.side_questions();

    let working = run(&agent, "Start a long task.");
    let asking = async {
        sent.notified().await;
        assert!(agent.try_lock().is_err(), "the run still holds the agent");
        let answer = questions
            .ask(&agent, "What did I ask for?", CancellationToken::new())
            .await;
        resume.notify_one();
        answer
    };
    let ((), answer) = tokio::join!(working, asking);

    assert_eq!(answer.unwrap(), "You asked for a long task.");
    assert!(wire(&side.requests().lock().await).contains("Start a long task."));
    assert!(!wire(&main.requests().lock().await).contains("What did I ask for?"));
}

#[tokio::test]
async fn a_tool_call_is_never_run_and_the_question_is_asked_again() {
    let call = || {
        Ok(StreamedResponse {
            tool_calls: vec![test_tool_call("call", "read", r#"{"path":"x"}"#)],
            ..reply("")
        })
    };
    let side = MockProvider::new(vec![call(), Ok(reply("From memory: yes.")), call(), call()]);
    let agent = Mutex::new(agent(MockProvider::new(vec![]), &side));
    assert_eq!(
        ask(&agent, "Is it there?").await.unwrap(),
        "From memory: yes."
    );
    assert_eq!(
        ask(&agent, "And now?").await,
        Err(SideQuestionError::NoAnswer)
    );
    let agent = agent.lock().await;
    assert_eq!(agent.messages.len(), 1, "only the system message");
}

#[tokio::test]
async fn its_cost_counts_toward_the_session_and_its_budget() {
    let temp = tempfile::TempDir::new().unwrap();
    let storage = crate::storage::Storage::open_at(temp.path().join("bonsai.db"))
        .await
        .unwrap();
    let id = storage
        .start_session(temp.path(), "mock", "mock", ReasoningSelection::default())
        .await
        .unwrap();
    let session = Arc::new(Mutex::new(Some(id)));
    let side = MockProvider::new(vec![Ok(reply("Yes."))]);
    let agent = Mutex::new(agent(MockProvider::new(vec![]), &side));
    agent.lock().await.budget.max_session_cost_micros = Some(1_000);

    ask(&agent, "Is it?").await.unwrap();
    save_usage(&agent, &storage, &session).await.unwrap();

    let saved = storage.session_summary(id).await.unwrap().unwrap();
    {
        let agent = agent.lock().await;
        assert_eq!(agent.usage_totals().prompt_tokens, 1_000);
        assert_eq!(agent.usage.exact_session_cost_micros(), Some(1_100));
        let report = agent.cost_report_text();
        assert!(
            report.contains("side questions 1 call | ↑1k ↓100 | $0.0011 in the totals above"),
            "{report}"
        );
    }
    assert_eq!(
        saved.prompt_token_count + saved.completion_token_count,
        1_100
    );
    // Saving again adds nothing.
    save_usage(&agent, &storage, &session).await.unwrap();
    assert_eq!(agent.lock().await.usage_totals().prompt_tokens, 1_000);

    assert_eq!(ask(&agent, "More?").await, Err(SideQuestionError::Budget));
    assert_eq!(side.requests().lock().await.len(), 1);
}

#[tokio::test]
async fn unusable_questions_reach_no_model() {
    let side = MockProvider::new(vec![]);
    let agent = Mutex::new(agent(MockProvider::new(vec![]), &side));
    assert_eq!(ask(&agent, "  ").await, Err(SideQuestionError::Empty));
    let long = "x".repeat(MAX_QUESTION_CHARS + 1);
    assert_eq!(ask(&agent, &long).await, Err(SideQuestionError::TooLong));
    let stopped = CancellationToken::new();
    stopped.cancel();
    let questions = agent.lock().await.side_questions();
    assert_eq!(
        questions.ask(&agent, "Hello?", stopped).await,
        Err(SideQuestionError::Stopped)
    );
    assert!(side.requests().lock().await.is_empty());
}
