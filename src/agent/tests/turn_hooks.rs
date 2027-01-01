//! `UserPromptSubmit` and `Stop`: the hooks around a whole turn.

use super::mocks::{CaptureSink, MockProvider};
use super::*;
use crate::agent::{CompletionGap, UserInput};
use crate::config::{
    Config, ConfigSource, FailureBehavior, HookAction, HookDef, HookEvent, HookMatcher,
};
use crate::hooks::HookEngine;
use crate::interaction::InteractionService;
use crate::permissions::PermissionManager;

struct Trial {
    agent: Agent,
    requests: Arc<Mutex<Vec<Vec<ChatCompletionRequestMessage>>>>,
    sink: Arc<CaptureSink>,
    fixture: TestFixture,
}

impl Trial {
    /// An agent whose model gives `answers`, with one hook of `script`.
    async fn new(event: HookEvent, blocking: bool, script: &str, answers: &[&str]) -> Self {
        Self::with(event, blocking, script, FailureBehavior::Warn, answers).await
    }

    async fn with(
        event: HookEvent,
        blocking: bool,
        script: &str,
        on_failure: FailureBehavior,
        answers: &[&str],
    ) -> Self {
        let fixture = TestFixture::new();
        let config = Config {
            hooks: vec![(
                HookDef {
                    name: "turn".into(),
                    event,
                    matcher: HookMatcher::default(),
                    action: HookAction::Shell {
                        command: script.into(),
                    },
                    timeout_secs: 10,
                    blocking,
                    on_failure,
                    capabilities: Vec::new(),
                    enabled: true,
                },
                ConfigSource::Global,
            )],
            ..Config::default()
        };
        let hooks = HookEngine::build(
            &config,
            fixture.project_root.clone(),
            PermissionManager::memory_only_hooks(),
            Arc::new(InteractionService::noninteractive()),
            Arc::new(crate::extension::status::ExtensionRegistry::new()),
            None,
        )
        .await;
        let provider = MockProvider::new(
            answers
                .iter()
                .map(|answer| {
                    Ok(StreamedResponse {
                        content: (*answer).into(),
                        terminal: crate::provider::StreamTerminal::Completed(
                            crate::provider::FinishReason::Stop,
                        ),
                        ..StreamedResponse::default()
                    })
                })
                .collect(),
        );
        let requests = provider.requests.clone();
        let registry = Arc::new(ToolRegistry::new());
        let agent = Agent::builder(
            Box::new(provider),
            registry.clone(),
            registry,
            fixture.read_tracker.clone(),
            fixture.project_root.clone(),
        )
        .hooks(Arc::new(hooks))
        .build()
        .unwrap();
        Self {
            agent,
            requests,
            sink: Arc::new(CaptureSink::default()),
            fixture,
        }
    }

    async fn run(&mut self, prompt: &str) -> AgentRunResult {
        self.agent
            .run(prompt, CancellationToken::new(), self.sink.clone())
            .await
            .unwrap()
    }

    fn payloads(&self) -> Vec<serde_json::Value> {
        std::fs::read_to_string(self.fixture.project_root.join("seen.jsonl"))
            .unwrap_or_default()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    async fn request(&self, index: usize) -> String {
        serde_json::to_string(&self.requests.lock().await[index]).unwrap()
    }

    fn history(&self) -> String {
        serde_json::to_string(&self.agent.messages).unwrap()
    }
}

/// Keep each payload, one a line, then go on with the rest of the script.
const RECORD: &str = "cat >> seen.jsonl; echo >> seen.jsonl; ";

fn gaps(result: &AgentRunResult) -> &[CompletionGap] {
    match result {
        AgentRunResult::Incomplete { failure, .. } => &failure.gaps,
        other => panic!("expected an unfinished run, got {other:?}"),
    }
}

#[tokio::test]
async fn a_prompt_hook_adds_framed_context_and_sees_the_whole_message() {
    let script = format!(r#"{RECORD}echo '{{"context":"Ticket 42 is open"}}'"#);
    let mut trial = Trial::new(HookEvent::UserPromptSubmit, false, &script, &["Done."]).await;
    let prompt = format!("Explain this. {} the end", "word ".repeat(2_000));

    assert_eq!(
        trial.run(&prompt).await,
        AgentRunResult::Completed("Done.".into())
    );

    let seen = trial.payloads();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0]["event"], "UserPromptSubmit");
    assert_eq!(seen[0]["prompt"], prompt);
    let request = trial.request(0).await;
    assert!(request.contains("Ticket 42 is open"), "{request}");
    assert!(request.contains("own UserPromptSubmit hook"), "{request}");
    assert!(request.contains("untrusted-content"), "{request}");
}

#[tokio::test]
async fn a_blocked_message_never_reaches_the_model_or_the_history() {
    let script = "grep -q 'customer 7' && { echo 'customer data' >&2; exit 2; }; exit 0";
    let mut trial = Trial::new(HookEvent::UserPromptSubmit, true, script, &["Hello."]).await;
    let before = trial.history();

    let result = trial.run("Look up customer 7").await;
    assert_eq!(gaps(&result), [CompletionGap::PromptBlocked]);
    assert!(trial.requests.lock().await.is_empty());
    assert_eq!(trial.history(), before);
    let notices = trial.sink.statuses().join("\n");
    assert!(notices.contains("not sent to the model"), "{notices}");
    assert!(notices.contains("customer data"), "{notices}");

    // The next message is not affected.
    assert_eq!(
        trial.run("Say hello").await,
        AgentRunResult::Completed("Hello.".into())
    );
    assert!(!trial.request(0).await.contains("customer 7"));
}

#[tokio::test]
async fn a_broken_prompt_hook_follows_its_failure_policy() {
    for (on_failure, sent) in [(FailureBehavior::Warn, 1), (FailureBehavior::Block, 0)] {
        let mut trial = Trial::with(
            HookEvent::UserPromptSubmit,
            true,
            "exit 7",
            on_failure,
            &["Done."],
        )
        .await;
        trial.run("Explain this").await;
        assert_eq!(trial.requests.lock().await.len(), sent, "{on_failure:?}");
        let notices = trial.sink.statuses().join("\n");
        assert!(notices.contains("hook 'turn' failed"), "{notices}");
    }
}

#[tokio::test]
async fn a_blocked_follow_up_leaves_the_queue_without_another_model_call() {
    let script = "grep -q secret-plan && { echo 'not that' >&2; exit 2; }; exit 0";
    let mut trial = Trial::new(HookEvent::UserPromptSubmit, true, script, &["Done."]).await;
    let (sender, receiver) = mpsc::unbounded_channel();
    sender
        .send(QueuedUserMessageCommand::Send(QueuedUserMessage {
            id: 5,
            display_text: "secret-plan".into(),
            transcript_text: "secret-plan".into(),
            input: UserInput::from_text("secret-plan"),
        }))
        .unwrap();
    let result = trial
        .agent
        .run_with_queue(
            UserInput::from_text("Explain this"),
            CancellationToken::new(),
            trial.sink.clone(),
            receiver,
        )
        .await
        .unwrap();

    assert_eq!(result, AgentRunResult::Completed("Done.".into()));
    assert_eq!(trial.requests.lock().await.len(), 1);
    assert!(!trial.history().contains("secret-plan"));
    assert!(trial.sink.statuses().join("\n").contains("not that"));
}

#[tokio::test]
async fn a_stop_hook_sends_the_answer_back_until_it_agrees() {
    let script = format!(
        r#"{RECORD}[ "$(grep -c . seen.jsonl)" -ge 2 ] || {{ echo 'the changelog is missing' >&2; exit 2; }}"#
    );
    let mut trial = Trial::new(HookEvent::Stop, true, &script, &["First.", "Second."]).await;

    assert_eq!(
        trial.run("Explain this").await,
        AgentRunResult::Completed("Second.".into())
    );

    let seen = trial.payloads();
    assert_eq!(seen.len(), 2, "{seen:?}");
    assert_eq!(seen[0]["output_excerpt"], "First.");
    assert_eq!(seen[0]["sent_back"], 0);
    assert_eq!(seen[1]["output_excerpt"], "Second.");
    assert_eq!(seen[1]["sent_back"], 1);
    let second = trial.request(1).await;
    assert!(second.contains("First."), "{second}");
    assert!(second.contains("the changelog is missing"), "{second}");
    // The user's requirement, not a stranger's text, and not a system message.
    assert!(!second.contains("untrusted-content"), "{second}");
    let reason = trial.agent.messages.iter().find(|message| {
        serde_json::to_string(message)
            .unwrap()
            .contains("the changelog is missing")
    });
    assert!(
        matches!(reason, Some(ChatCompletionRequestMessage::User(user))
            if user.name.as_deref() == Some("bonsai_hook")),
        "{reason:?}"
    );
}

#[tokio::test]
async fn a_stop_hook_that_never_agrees_ends_the_run_as_unfinished() {
    let answers = ["One.", "Two.", "Three.", "Four.", "Five."];
    let mut trial = Trial::new(HookEvent::Stop, true, "echo no >&2; exit 2", &answers).await;

    let result = trial.run("Explain this").await;

    assert_eq!(gaps(&result), [CompletionGap::StopBlocked]);
    assert!(matches!(&result, AgentRunResult::Incomplete { output, .. } if output == "Four."));
    assert_eq!(trial.requests.lock().await.len(), 4);
    assert!(trial.history().contains("Four."));
}

#[tokio::test]
async fn a_stop_hook_that_only_watches_cannot_hold_the_agent() {
    let script = format!("{RECORD}echo no >&2; exit 2");
    let mut trial = Trial::new(HookEvent::Stop, false, &script, &["Done."]).await;

    assert_eq!(
        trial.run("Explain this").await,
        AgentRunResult::Completed("Done.".into())
    );
    assert_eq!(trial.payloads().len(), 1);
    assert!(
        trial
            .sink
            .statuses()
            .join("\n")
            .contains("cannot veto Stop")
    );
}

#[tokio::test]
async fn cancelling_stops_a_slow_stop_hook() {
    let mut trial = Trial::new(HookEvent::Stop, true, "touch started; sleep 9", &["Done."]).await;
    let cancellation = CancellationToken::new();
    let started = trial.fixture.project_root.join("started");
    let cancel = async {
        while !started.exists() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        cancellation.cancel();
    };
    let run = trial
        .agent
        .run("Explain this", cancellation.clone(), trial.sink.clone());
    let (result, ()) =
        tokio::time::timeout(Duration::from_secs(5), async { tokio::join!(run, cancel) })
            .await
            .expect("the hook held the cancelled run");
    assert!(matches!(result.unwrap(), AgentRunResult::Interrupted(_)));
}
