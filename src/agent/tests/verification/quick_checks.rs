//! Checks that Bonsai runs on its own after an edit (`after_edit = "quick"`).

use super::*;

const TEST: &str = r#"{"command":"cargo test"}"#;

/// A shell that returns scripted results and keeps the commands it ran.
struct RecordedBash {
    results: StdMutex<VecDeque<ToolOutput>>,
    commands: Arc<StdMutex<Vec<String>>>,
    asks: bool,
}

#[async_trait]
impl Tool for RecordedBash {
    fn effect_policy(&self) -> crate::tool::ToolEffectPolicy {
        crate::tool::ToolEffectPolicy::SelfAuthorized
    }

    fn name(&self) -> &str {
        "bash"
    }

    fn description(&self) -> &str {
        "recorded bash stub"
    }

    fn parameters_schema(&self) -> serde_json::Value {
        serde_json::json!({"type": "object", "properties": {
            "command": {"type": "string"},
            "workdir": {"type": "string"},
            "timeout": {"type": "integer"}
        }})
    }

    fn parallel_policy(&self) -> crate::tool::ParallelPolicy {
        crate::tool::ParallelPolicy::Serialized
    }

    async fn runs_without_asking(&self, _args: &serde_json::Value) -> bool {
        !self.asks
    }

    async fn execute(&self, args: serde_json::Value) -> anyhow::Result<ToolOutput> {
        let command = args["command"].as_str().unwrap_or_default().to_owned();
        self.commands.lock().unwrap().push(command);
        self.results
            .lock()
            .unwrap()
            .pop_front()
            .ok_or_else(|| anyhow::anyhow!("no result left for this command"))
    }
}

struct Run {
    prompt: &'static str,
    policy: VerifyAfterEdit,
    asks: bool,
    past: Vec<(&'static str, i64, bool)>,
    /// `None` detects `cargo test` from the manifest.
    tests: Option<Vec<String>>,
}

impl Default for Run {
    fn default() -> Self {
        Self {
            prompt: "make a change",
            policy: VerifyAfterEdit::Quick,
            asks: false,
            past: Vec::new(),
            tests: None,
        }
    }
}

struct Finished {
    agent: Agent,
    result: AgentRunResult,
    commands: Vec<String>,
    turns: usize,
}

impl Finished {
    fn answer(&self) -> &str {
        match &self.result {
            AgentRunResult::Completed(text) => text,
            other => panic!("the run did not complete: {other:?}"),
        }
    }

    fn latest(&self) -> &crate::verification::VerificationRunRecord {
        self.agent.verification_runs().last().expect("a check run")
    }

    fn note_with(&self, text: &str) -> Option<String> {
        let notes = self.agent.messages.iter().map(message_content);
        notes.into_iter().find(|note| note.contains(text))
    }
}

impl Run {
    async fn finish(
        self,
        model: Vec<crate::provider::ProviderResult<StreamedResponse>>,
        shell: Vec<ToolOutput>,
    ) -> Finished {
        let fixture = TestFixture::new();
        init_repo(&fixture.project_root);
        for (path, text) in [
            (
                "Cargo.toml",
                "[package]\nname='verify'\nversion='0.1.0'\nedition='2024'\n",
            ),
            ("src.rs", "before\n"),
        ] {
            commit_file(&fixture.project_root, path, text, "baseline");
        }
        let provider = MockProvider::new(model);
        let requests = provider.requests();
        let commands = Arc::new(StdMutex::new(Vec::new()));
        let mut registry = ToolRegistry::new();
        registry.register(Arc::new(RecordedBash {
            results: StdMutex::new(shell.into()),
            commands: commands.clone(),
            asks: self.asks,
        }));
        registry.register(Arc::new(RepairingWriteTool {
            project_root: fixture.project_root.clone(),
            repair_count: StdMutex::new(0),
        }));
        let mut config = crate::config::Config::empty();
        config.verification.after_edit = self.policy;
        config.verification.test = self.tests;
        let mut agent = Agent::builder(
            Box::new(provider),
            Arc::new(registry),
            empty_registry(),
            fixture.read_tracker.clone(),
            fixture.project_root.clone(),
        )
        .system_context(String::new())
        .config(Arc::new(config))
        .build()
        .unwrap();
        agent.set_self_review_mode(crate::self_review::SelfReviewMode::Off);
        let _storage = remember_checks(&mut agent, &self.past).await;
        let (_queue, receiver) = tokio::sync::mpsc::unbounded_channel();
        let result = agent
            .run_with_queue(
                crate::agent::UserInput::from_text(self.prompt),
                CancellationToken::new(),
                Arc::new(StdoutSink),
                receiver,
            )
            .await
            .unwrap();
        let commands = commands.lock().unwrap().clone();
        let turns = requests.lock().await.len();
        Finished {
            agent,
            result,
            commands,
            turns,
        }
    }
}

fn edit(id: &str) -> crate::provider::ProviderResult<StreamedResponse> {
    model_tool_response(id, "write", "{}")
}

fn check(id: &str) -> crate::provider::ProviderResult<StreamedResponse> {
    model_tool_response(id, "bash", TEST)
}

fn timed_out() -> ToolOutput {
    ToolOutput::Command {
        rendered: "timed out".into(),
        stdout: String::new(),
        stderr: String::new(),
        exit_code: None,
        timed_out: true,
        truncation: None,
    }
}

#[tokio::test]
async fn a_passing_check_costs_no_model_turn_and_keeps_the_answer() {
    let run = Run::default()
        .finish(
            vec![edit("w"), model_finished_response("done")],
            vec![command_result(0)],
        )
        .await;
    assert_eq!(run.answer(), "done");
    assert_eq!(
        (run.commands.as_slice(), run.turns),
        (&["cargo test".to_string()][..], 2)
    );
    assert_eq!(run.latest().status, VerificationRunStatus::Passed);
    assert_eq!(
        run.agent.messages.last().map(message_content).as_deref(),
        Some("done"),
        "the answer stays the last message"
    );
}

#[tokio::test]
async fn a_failure_goes_back_to_the_agent_which_fixes_and_checks_again() {
    let run = Run::default()
        .finish(
            vec![
                edit("w1"),
                model_finished_response("done"),
                edit("w2"),
                check("t"),
                model_finished_response("fixed"),
            ],
            vec![command_failure("left != right"), command_result(0)],
        )
        .await;
    assert_eq!(run.answer(), "fixed");
    assert_eq!(run.commands.len(), 2, "{:?}", run.commands);
    assert_eq!(run.latest().status, VerificationRunStatus::Passed);
    assert_eq!(run.latest().repair_attempts, 1);
    let note = run.note_with("was held back").expect("a note");
    assert!(note.contains("rerun that exact command"), "{note}");
    let messages = run.agent.messages.iter().map(message_content);
    assert!(
        messages.into_iter().all(|text| text != "done"),
        "the first answer is gone"
    );
}

#[tokio::test]
async fn a_failure_with_another_cause_is_reported_and_does_not_stop_the_run() {
    let answered = Run::default()
        .finish(
            vec![
                edit("w"),
                model_finished_response("done"),
                model_finished_response("changed it; one test failed before too"),
            ],
            vec![command_failure("old failure")],
        )
        .await;
    assert_eq!(answered.answer(), "changed it; one test failed before too");
    assert_eq!(answered.latest().status, VerificationRunStatus::Failed);
    let outcome = |run: &crate::verification::VerificationRunRecord| {
        crate::completion_report::classify_completion_status(
            crate::completion_report::CompletionStatus::Completed,
            &Default::default(),
            Some(run),
            None,
        )
    };
    let mut run = answered.latest().clone();
    assert_eq!(
        outcome(&run),
        crate::completion_report::CompletionStatus::Completed
    );
    // The same failure of a check that the agent chose itself.
    run.unasked = false;
    assert_eq!(
        outcome(&run),
        crate::completion_report::CompletionStatus::Failed
    );

    let repeated = Run::default()
        .finish(
            vec![
                edit("w"),
                model_finished_response("done"),
                check("t"),
                model_finished_response("it still fails"),
            ],
            vec![
                command_failure("old failure"),
                command_failure("old failure"),
            ],
        )
        .await;
    assert_eq!(repeated.answer(), "it still fails");
    assert_eq!(repeated.latest().status, VerificationRunStatus::Blocked);
    assert!(repeated.note_with("Do not run it again").is_some());
}

#[tokio::test]
async fn a_check_that_cannot_finish_or_start_is_left_to_the_user() {
    let mut missing = command_failure("cargo: command not found");
    if let ToolOutput::Command { exit_code, .. } = &mut missing {
        *exit_code = Some(127);
    }
    for (output, reason) in [
        (timed_out(), VerificationTerminalReason::TimeLimit),
        (missing, VerificationTerminalReason::EnvironmentBlocked),
    ] {
        let run = Run::default()
            .finish(
                vec![edit("w"), model_finished_response("done")],
                vec![output],
            )
            .await;
        assert_eq!((run.answer(), run.turns), ("done", 2));
        assert_eq!(run.latest().terminal_reason_kind, Some(reason));
        let message = run.latest().terminal_reason.clone().unwrap();
        assert!(
            message.starts_with("Not checked: `cargo test`"),
            "{message}"
        );
        assert!(run.note_with("Not checked").is_none());
    }
}

#[tokio::test]
async fn checks_that_would_ask_or_take_long_do_not_start() {
    let once_out_of_time = vec![("cargo test", 60_000, true)];
    for (asks, past, reason) in [
        (true, vec![], VerificationTerminalReason::ApprovalNeeded),
        (
            false,
            once_out_of_time,
            VerificationTerminalReason::TimeLimit,
        ),
    ] {
        let run = Run {
            asks,
            past,
            ..Run::default()
        }
        .finish(vec![edit("w"), model_finished_response("done")], vec![])
        .await;
        assert_eq!((run.answer(), run.turns), ("done", 2));
        assert!(run.commands.is_empty());
        assert_eq!(run.latest().terminal_reason_kind, Some(reason));
        assert_eq!(run.latest().status, VerificationRunStatus::Incomplete);
        assert!(run.latest().left_to_the_user().is_some());
    }
}

#[tokio::test]
async fn a_check_of_the_final_files_is_not_repeated() {
    for shell in [command_result(0), command_failure("still red")] {
        let run = Run::default()
            .finish(
                vec![edit("w"), check("t"), model_finished_response("done")],
                vec![shell],
            )
            .await;
        assert_eq!((run.answer(), run.commands.len()), ("done", 1));
    }

    // An edit after the agent's own check makes that check too old.
    let run = Run::default()
        .finish(
            vec![
                edit("w1"),
                check("t"),
                edit("w2"),
                model_finished_response("done"),
            ],
            vec![command_result(0), command_result(0)],
        )
        .await;
    assert_eq!((run.answer(), run.commands.len()), ("done", 2));
    assert_eq!(run.latest().status, VerificationRunStatus::Passed);
}

#[tokio::test]
async fn nothing_runs_without_an_edit_when_off_or_against_the_users_words() {
    let off = Run {
        policy: VerifyAfterEdit::Off,
        ..Run::default()
    };
    let declined = Run {
        prompt: "make a change, but do not run the tests",
        ..Run::default()
    };
    for run in [off, declined] {
        let run = run
            .finish(vec![edit("w"), model_finished_response("done")], vec![])
            .await;
        assert_eq!(run.answer(), "done");
        assert!(run.commands.is_empty());
    }
    let run = Run {
        prompt: "what does src.rs do?",
        ..Run::default()
    }
    .finish(vec![model_finished_response("nothing yet")], vec![])
    .await;
    assert!(run.commands.is_empty());
    assert!(run.agent.verification_runs().is_empty());
}

#[tokio::test]
async fn the_first_failure_names_the_checks_that_are_left() {
    let tests = ["make unit", "make style", "make docs"].map(String::from);
    let run = Run {
        tests: Some(tests.to_vec()),
        ..Run::default()
    }
    .finish(
        vec![
            edit("w"),
            model_finished_response("done"),
            model_finished_response("style was wrong before"),
        ],
        vec![command_result(0), command_failure("bad style")],
    )
    .await;
    assert_eq!(run.commands, ["make unit", "make style"]);
    let note = run.note_with("was held back").expect("a note");
    assert!(note.contains(r#"run "make docs" too"#), "{note}");
    assert_eq!(run.answer(), "style was wrong before");
}
