//! Submitting a `!command` draft: it runs in the shell and never reaches the
//! model as a message.

use super::*;
use crate::tui::shell_draft;

/// Handle the draft if it is a shell command. Returns `false` when it is not,
/// leaving it to the ordinary submit path.
///
/// A command that cannot start keeps the draft: it is never queued, because a
/// queued draft is sent to the model.
pub(super) fn submit_shell_draft(
    app: &mut AppState,
    tasks: &mut TaskController,
    agent: &Arc<Mutex<Agent>>,
    sink: &SharedSink,
) -> bool {
    if shell_draft::command(app.input()).is_none() {
        return false;
    }
    let submission = app.composer.submission();
    // The transcript text holds pastes as pasted; the model text wraps them.
    let command = shell_draft::command(&submission.transcript_text).unwrap_or_default();
    if command.is_empty() {
        push_transient_notice(app, "Type a command after ! to run it in the shell");
        return true;
    }
    if submission.input.has_images() {
        push_command_message(
            app,
            CommandOutputKind::Error,
            "A shell command can't include an image. Remove the [Image N] chip.",
        );
        return true;
    }
    if app.task_state.is_busy() || tasks.is_busy() {
        push_transient_notice(
            app,
            "Shell commands wait for the current work to finish. Your draft is kept.",
        );
        return true;
    }
    if let Err(error) = tasks.start_shell_command(
        agent.clone(),
        command.to_string(),
        sink.clone(),
        app.persona.active_persona.clone(),
    ) {
        app.reduce(AppAction::Core(CoreAction::Agent(UiEvent::Error(error))));
        return true;
    }
    app.reduce(AppAction::Core(CoreAction::SetTaskState(TaskState::Shell)));
    app.mark_run_started(Instant::now());
    app.reduce(AppAction::Scroll(ScrollAction::ScrollBottom));
    app.reduce(AppAction::Input(InputAction::SubmitCommandInput(
        submission.transcript_text,
    )));
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::output::ToolExecutionStatus;
    use crate::storage::SessionStatus;
    use crate::tool::test_utils::TestFixture;
    use crate::tool::{Tool, ToolOutput, ToolRegistry};
    use crate::tui::event::RunEvent;

    struct NoModel;

    #[async_trait::async_trait]
    impl crate::provider::test_utils::ScriptedProvider for NoModel {
        async fn stream(
            &self,
            _messages: &[async_openai::types::chat::ChatCompletionRequestMessage],
            _tools: &[async_openai::types::chat::ChatCompletionTool],
            _cancellation_token: tokio_util::sync::CancellationToken,
            _sink: SharedSink,
        ) -> crate::provider::ProviderResult<crate::provider::StreamedResponse> {
            panic!("a shell command must not call the model")
        }
    }

    /// Answers as `bash` would, or blocks until cancelled for `wait`.
    struct FakeBash;

    #[async_trait::async_trait]
    impl Tool for FakeBash {
        fn name(&self) -> &str {
            "bash"
        }
        fn description(&self) -> &str {
            "fake shell"
        }
        fn parameters_schema(&self) -> serde_json::Value {
            serde_json::json!({
                "type": "object",
                "properties": {
                    "command": { "type": "string" },
                    "timeout": { "type": "integer" }
                },
                "required": ["command"]
            })
        }
        async fn execute(&self, args: serde_json::Value) -> anyhow::Result<ToolOutput> {
            if args["command"] == "wait" {
                std::future::pending::<()>().await;
            }
            Ok(ToolOutput::Text(format!("ran {}", args["command"])))
        }
    }

    struct Harness {
        app: AppState,
        tasks: TaskController,
        events: mpsc::UnboundedReceiver<RuntimeEvent>,
        output: mpsc::UnboundedReceiver<UiEvent>,
        agent: Arc<Mutex<Agent>>,
        sink: SharedSink,
    }

    impl Harness {
        fn new(draft: &str) -> Self {
            let fixture = TestFixture::new();
            let mut registry = ToolRegistry::new();
            registry.register(Arc::new(FakeBash));
            let agent = Agent::new(
                Box::new(NoModel),
                Arc::new(registry),
                Arc::new(ToolRegistry::new()),
                fixture.read_tracker.clone(),
                String::new(),
                fixture.project_root.clone(),
            )
            .unwrap();
            let (sender, events) = mpsc::unbounded_channel();
            let (output_sender, output) = mpsc::unbounded_channel();
            let mut app = AppState::new("codex", "model".into(), "workspace".into(), None);
            app.composer.set_text(draft.into());
            Self {
                app,
                tasks: TaskController::new(sender),
                events,
                output,
                agent: Arc::new(Mutex::new(agent)),
                sink: Arc::new(TuiSink {
                    sender: output_sender,
                    completion_evidence: Default::default(),
                }),
            }
        }

        fn submit(&mut self) -> bool {
            submit_shell_draft(&mut self.app, &mut self.tasks, &self.agent, &self.sink)
        }

        /// Wait for the command to report back, then settle as the loop does.
        async fn finish(&mut self) {
            let event = tokio::time::timeout(Duration::from_secs(10), self.events.recv())
                .await
                .expect("the command must finish")
                .expect("the channel stays open");
            assert!(matches!(
                event,
                RuntimeEvent::Run(RunEvent::ShellFinished(_))
            ));
            flush_finished_run_output(&mut self.app, &mut self.output, &mut None);
            self.app.reduce(AppAction::Core(CoreAction::Runtime(event)));
        }

        fn cards(&self) -> Vec<(&str, Option<ToolExecutionStatus>)> {
            self.app
                .transcript
                .iter()
                .filter_map(|item| match item {
                    TranscriptItem::ExecutionGroup(group) => Some(&group.tools),
                    _ => None,
                })
                .flatten()
                .map(|tool| {
                    (
                        tool.name.as_str(),
                        tool.tool_result.as_ref().map(|result| result.status),
                    )
                })
                .collect()
        }
    }

    #[tokio::test]
    async fn an_ordinary_draft_is_left_to_the_model_path() {
        for draft in ["ls", " !ls", "/help", ""] {
            let mut harness = Harness::new(draft);
            assert!(!harness.submit(), "{draft:?}");
            assert_eq!(harness.app.input(), draft);
            assert!(!harness.tasks.is_busy());
        }
    }

    #[tokio::test]
    async fn a_command_runs_as_a_tool_card_without_touching_the_session_result() {
        let mut harness = Harness::new("!echo hi");
        harness.app.session.status = SessionStatus::Completed;

        assert!(harness.submit());
        assert_eq!(harness.app.task_state, TaskState::Shell);
        assert_eq!(harness.app.input(), "");
        harness.finish().await;

        assert_eq!(harness.app.task_state, TaskState::Idle);
        assert_eq!(harness.app.session.status, SessionStatus::Completed);
        assert_eq!(
            harness.cards(),
            [("bash", Some(ToolExecutionStatus::Succeeded))]
        );
        harness
            .app
            .reduce(AppAction::Input(InputAction::HistoryPrev));
        assert_eq!(harness.app.input(), "!echo hi");
    }

    #[tokio::test]
    async fn a_pasted_command_runs_as_pasted() {
        let mut harness = Harness::new("!");
        let end = harness.app.input().len();
        harness.app.composer.move_to(end);
        assert!(harness.app.composer.insert_text_chip("echo a\necho b"));

        assert!(harness.submit());
        harness.finish().await;

        let agent = harness.agent.lock().await;
        let report = format!("{:?}", agent.context_report());
        assert!(!report.contains("pasted-text"), "{report}");
        assert!(report.contains("echo b"), "{report}");
    }

    #[tokio::test]
    async fn a_lone_bang_runs_nothing_and_stays() {
        for draft in ["!", "!  "] {
            let mut harness = Harness::new(draft);
            assert!(harness.submit());
            assert_eq!(harness.app.input(), draft);
            assert_eq!(harness.app.task_state, TaskState::Idle);
            assert!(!harness.tasks.is_busy());
        }
    }

    #[tokio::test]
    async fn a_busy_session_keeps_the_draft_and_never_queues_it() {
        for state in [
            TaskState::Running,
            TaskState::Cancelling,
            TaskState::Command,
            TaskState::Shell,
        ] {
            let mut harness = Harness::new("!ls");
            harness.app.task_state = state;
            assert!(harness.submit());
            assert_eq!(harness.app.input(), "!ls");
            assert_eq!(harness.app.task_state, state);
            assert!(harness.app.first_queued_input().is_none());
            assert!(!harness.tasks.is_busy());
        }
    }

    #[tokio::test]
    async fn stopping_a_command_returns_to_idle_and_keeps_the_draft() {
        let mut harness = Harness::new("!wait");
        harness.app.session.status = SessionStatus::Completed;
        assert!(harness.submit());
        harness.app.composer.set_text("next".into());

        harness.tasks.interrupt_foreground();
        harness.finish().await;

        assert_eq!(harness.app.task_state, TaskState::Idle);
        assert_eq!(harness.app.input(), "next");
        assert_eq!(harness.app.session.status, SessionStatus::Completed);
        assert!(
            harness
                .cards()
                .iter()
                .all(|(_, status)| *status == Some(ToolExecutionStatus::Interrupted))
        );
    }

    #[tokio::test]
    async fn an_agent_without_a_shell_says_so() {
        let mut harness = Harness::new("!ls");
        harness.app.persona.active_persona =
            crate::agent::ActivePersona::Builtin(AgentMode::Planning);

        assert!(harness.submit());
        harness.finish().await;

        assert_eq!(harness.app.task_state, TaskState::Idle);
        assert!(matches!(
            harness.app.transcript.last(),
            Some(TranscriptItem::Error { error }) if error.detail.contains("Shift+Tab")
        ));
    }
}
