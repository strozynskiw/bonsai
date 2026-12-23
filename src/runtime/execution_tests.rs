use std::sync::{Arc, Mutex};

use async_openai::types::chat::{ChatCompletionRequestMessage, ChatCompletionTool};
use tokio_util::sync::CancellationToken;

use super::*;
use crate::agent::CompletionSource;
use crate::provider::{FinishReason, StreamTerminal, StreamedResponse};

struct RecordingProvider(Arc<Mutex<Vec<Vec<ChatCompletionRequestMessage>>>>);

#[async_trait::async_trait]
impl crate::provider::test_utils::ScriptedProvider for RecordingProvider {
    async fn stream(
        &self,
        messages: &[ChatCompletionRequestMessage],
        _tools: &[ChatCompletionTool],
        _cancellation: CancellationToken,
        _sink: SharedSink,
    ) -> crate::provider::ProviderResult<StreamedResponse> {
        self.0.lock().unwrap().push(messages.to_vec());
        Ok(StreamedResponse {
            content: "Four.".to_owned(),
            terminal: StreamTerminal::Completed(FinishReason::Stop),
            ..StreamedResponse::default()
        })
    }
}

#[derive(Debug)]
struct SilentSink;
impl crate::output::OutputSink for SilentSink {}

fn agent(fixture: &crate::tool::test_utils::TestFixture, provider: RecordingProvider) -> Agent {
    Agent::new(
        Box::new(provider),
        Arc::new(crate::tool::ToolRegistry::new()),
        Arc::new(crate::tool::ToolRegistry::new()),
        fixture.read_tracker.clone(),
        String::new(),
        fixture.project_root.clone(),
    )
    .unwrap()
}

#[tokio::test]
async fn continuation_and_retry_reuse_the_human_turn_and_borrowed_followup_queue() {
    let fixture = crate::tool::test_utils::TestFixture::new();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let mut agent = agent(&fixture, RecordingProvider(requests.clone()));
    let (sender, mut queue) = mpsc::unbounded_channel();
    let cancellation = RunCancellation::split();
    let mut input = UserInput::from_text("What is two plus two?");
    input.completion = CompletionSource::Workflow(TaskCompletionContract::informational());
    for input in [
        ExecutionInput::Prompt(input),
        ExecutionInput::Continue,
        ExecutionInput::Retry,
    ] {
        let result = ExecutionRequest::new(input)
            .execute(
                &mut agent,
                ExecutionContext::new(cancellation.clone(), Arc::new(SilentSink))
                    .with_queue(&mut queue),
            )
            .await
            .unwrap();
        assert!(matches!(result, AgentRunResult::Completed(_)), "{result:?}");
        assert!(
            !sender.is_closed(),
            "the next continuation still owns this receiver"
        );
    }
    let requests = requests.lock().unwrap();
    assert_eq!(requests.len(), 3);
    for request in requests.iter() {
        let human: Vec<_> = request
            .iter()
            .filter(|message| matches!(message, ChatCompletionRequestMessage::User(_)))
            .collect();
        assert_eq!(
            human.len(),
            1,
            "continuing/retrying must not replay the human prompt"
        );
    }
}

#[tokio::test]
async fn foreground_interrupt_does_not_cancel_detached_children_or_call_the_provider() {
    let fixture = crate::tool::test_utils::TestFixture::new();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let mut agent = agent(&fixture, RecordingProvider(requests.clone()));
    let cancellation = RunCancellation::split();
    let detached = cancellation.detached_subagents_token();
    cancellation.interrupt_foreground();
    let result = ExecutionRequest::new(ExecutionInput::Prompt(UserInput::from_text(
        "Explain this code",
    )))
    .execute(
        &mut agent,
        ExecutionContext::new(cancellation, Arc::new(SilentSink)),
    )
    .await
    .unwrap();
    assert!(matches!(result, AgentRunResult::Interrupted(_)));
    assert!(requests.lock().unwrap().is_empty());
    assert!(!detached.is_cancelled());
}
