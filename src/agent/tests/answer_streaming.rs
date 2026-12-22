//! Live answer streaming: surfaces that can retract (the TUI) see answer text
//! while it streams and get it withdrawn when the run loop holds a response
//! back; surfaces that cannot (headless stdout) only ever see delivered text.

use super::*;

/// A retracting surface that logs every answer-path event in order and
/// replays them into the answer text a transcript would still show.
#[derive(Default)]
struct RetractingSink {
    events: StdMutex<Vec<String>>,
}

impl RetractingSink {
    fn push(&self, event: String) {
        self.events
            .lock()
            .expect("retracting sink mutex should not be poisoned")
            .push(event);
    }

    fn events(&self) -> Vec<String> {
        self.events
            .lock()
            .expect("retracting sink mutex should not be poisoned")
            .clone()
    }

    fn position(&self, event: &str) -> usize {
        self.events()
            .iter()
            .position(|logged| logged == event)
            .unwrap_or_else(|| panic!("missing event {event:?} in {:?}", self.events()))
    }

    fn count(&self, event: &str) -> usize {
        self.events()
            .iter()
            .filter(|logged| *logged == event)
            .count()
    }

    /// One entry per attempt whose answer is still on screen.
    fn visible_answers(&self) -> Vec<String> {
        let mut committed = Vec::new();
        let mut current = String::new();
        for event in self.events() {
            match event.as_str() {
                "attempt_started" if !current.is_empty() => {
                    committed.push(std::mem::take(&mut current));
                }
                "assistant_retracted" | "attempt_discarded" => current.clear(),
                delta if delta.starts_with("delta:") => current.push_str(&delta[6..]),
                _ => {}
            }
        }
        if !current.is_empty() {
            committed.push(current);
        }
        committed
    }
}

impl OutputSink for RetractingSink {
    fn retracts_streamed_answer(&self) -> bool {
        true
    }

    fn assistant_retracted(&self) {
        self.push("assistant_retracted".into());
    }

    fn attempt_started(&self) {
        self.push("attempt_started".into());
    }

    fn attempt_discarded(&self) {
        self.push("attempt_discarded".into());
    }

    fn assistant_delta(&self, text: &str) {
        self.push(format!("delta:{text}"));
    }

    fn assistant_done(&self) {
        self.push("done".into());
    }
}

/// Streams each scripted response's content in two deltas, then logs
/// `stream_end:<n>` straight into the observing sink, so a test can tell
/// whether the answer reached the surface before the response completed.
struct ObservedStreamProvider {
    responses: StdMutex<Vec<StreamedResponse>>,
    calls: AtomicUsize,
    observer: Arc<RetractingSink>,
}

impl ObservedStreamProvider {
    fn new(responses: Vec<StreamedResponse>, observer: Arc<RetractingSink>) -> Self {
        Self {
            responses: StdMutex::new(responses),
            calls: AtomicUsize::new(0),
            observer,
        }
    }
}

#[async_trait]
impl crate::provider::test_utils::ScriptedProvider for ObservedStreamProvider {
    async fn stream(
        &self,
        _messages: &[ChatCompletionRequestMessage],
        _tools: &[ChatCompletionTool],
        _cancellation_token: CancellationToken,
        sink: SharedSink,
    ) -> crate::provider::ProviderResult<StreamedResponse> {
        let call = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
        let response = {
            let mut responses = self
                .responses
                .lock()
                .expect("provider mutex should not be poisoned");
            if responses.is_empty() {
                return Err(crate::provider::ProviderFailure::configuration(
                    "no scripted response queued",
                ));
            }
            responses.remove(0)
        };
        let split = response
            .content
            .char_indices()
            .nth(response.content.chars().count() / 2)
            .map_or(response.content.len(), |(index, _)| index);
        let (head, tail) = response.content.split_at(split);
        sink.assistant_delta(head);
        sink.assistant_delta(tail);
        sink.assistant_done();
        self.observer.push(format!("stream_end:{call}"));
        Ok(response)
    }
}

fn truncated(content: &str) -> StreamedResponse {
    StreamedResponse {
        content: content.to_string(),
        terminal: crate::provider::StreamTerminal::Incomplete(
            crate::provider::FinishReason::Length,
        ),
        ..StreamedResponse::default()
    }
}

fn finished(content: &str) -> StreamedResponse {
    StreamedResponse {
        content: content.to_string(),
        terminal: crate::provider::StreamTerminal::Completed(crate::provider::FinishReason::Stop),
        ..StreamedResponse::default()
    }
}

fn agent_with(provider: Box<dyn crate::provider::Provider>, fixture: &TestFixture) -> Agent {
    Agent::new(
        provider,
        empty_registry(),
        empty_registry(),
        fixture.read_tracker.clone(),
        String::new(),
        fixture.project_root.clone(),
    )
    .unwrap()
}

#[tokio::test]
async fn delivered_answer_streams_live_to_a_retracting_surface() {
    let fixture = TestFixture::new();
    let sink = Arc::new(RetractingSink::default());
    let provider = ObservedStreamProvider::new(vec![finished("final answer")], sink.clone());
    let mut agent = agent_with(Box::new(provider), &fixture);

    let result = agent
        .run("Explain", CancellationToken::new(), sink.clone())
        .await
        .unwrap();

    assert_eq!(result, AgentRunResult::Completed("final answer".into()));
    // Both deltas arrived while the provider was still streaming, not as one
    // flush after the response completed.
    assert!(sink.position("delta:final ") < sink.position("stream_end:1"));
    assert!(sink.position("delta:answer") < sink.position("stream_end:1"));
    assert!(sink.position("done") < sink.position("stream_end:1"));
    assert_eq!(sink.count("assistant_retracted"), 0);
    assert_eq!(sink.visible_answers(), ["final answer"]);
}

#[tokio::test]
async fn truncated_answer_streams_live_then_is_retracted() {
    let fixture = TestFixture::new();
    let sink = Arc::new(RetractingSink::default());
    let provider = ObservedStreamProvider::new(
        vec![truncated("partial answer"), finished("complete answer")],
        sink.clone(),
    );
    let mut agent = agent_with(Box::new(provider), &fixture);

    let result = agent
        .run("Explain", CancellationToken::new(), sink.clone())
        .await
        .unwrap();

    assert_eq!(result, AgentRunResult::Completed("complete answer".into()));
    // The truncated answer was shown live, then withdrawn once the run loop
    // decided not to deliver it — before the continuation started streaming.
    let shown = sink.position("delta:partial");
    assert!(sink.position("delta: answer") < sink.position("stream_end:1"));
    let streamed = sink.position("stream_end:1");
    let retracted = sink.position("assistant_retracted");
    let events = sink.events();
    let continuation = events
        .iter()
        .rposition(|event| event == "attempt_started")
        .expect("continuation attempt should start");
    assert!(shown < streamed && streamed < retracted && retracted < continuation);
    assert_eq!(sink.count("assistant_retracted"), 1);
    assert_eq!(sink.count("attempt_discarded"), 0);
    assert_eq!(sink.visible_answers(), ["complete answer"]);
    // Retraction is a display concern: the partial answer still reaches the
    // model as context for the continuation.
    assert!(
        agent
            .messages
            .iter()
            .any(|message| message_content(message).contains("partial answer"))
    );
}

/// `Write` into a buffer the test can read after the sink is boxed away.
#[derive(Clone, Default)]
struct SharedBuffer(Arc<StdMutex<Vec<u8>>>);

impl std::io::Write for SharedBuffer {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0
            .lock()
            .expect("buffer mutex should not be poisoned")
            .extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl SharedBuffer {
    fn text(&self) -> String {
        String::from_utf8(
            self.0
                .lock()
                .expect("buffer mutex should not be poisoned")
                .clone(),
        )
        .expect("headless output should be UTF-8")
    }
}

#[tokio::test]
async fn headless_stdout_never_prints_a_retracted_answer() {
    let fixture = TestFixture::new();
    let observer = Arc::new(RetractingSink::default());
    let provider = ObservedStreamProvider::new(
        vec![truncated("partial answer"), finished("complete answer")],
        observer,
    );
    let mut agent = agent_with(Box::new(provider), &fixture);
    let stdout = SharedBuffer::default();
    let headless = Arc::new(crate::headless::HeadlessSink::new(
        crate::headless::OutputFormat::Text,
        Box::new(stdout.clone()),
        Box::new(SharedBuffer::default()),
    ));
    assert!(!headless.retracts_streamed_answer());

    let result = agent
        .run("Explain", CancellationToken::new(), headless)
        .await
        .unwrap();

    assert_eq!(result, AgentRunResult::Completed("complete answer".into()));
    assert_eq!(stdout.text(), "complete answer\n");
}
