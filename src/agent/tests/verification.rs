use super::*;
use crate::agent::{
    BackgroundVerificationCapture, WorkspaceCapture, capture_verification_workspace_binding,
};
use crate::provider::ReasoningSelection;
use crate::verification::{
    VerificationBinding, VerificationCheck, VerificationCheckStatus, VerificationKind,
    VerificationRunStatus, VerificationTerminalReason, VerifyAfterEdit,
};
use std::collections::VecDeque;
use std::path::PathBuf;

mod quick_checks;

fn verification_agent(fixture: &TestFixture) -> Agent {
    verification_agent_with_policy(fixture, VerifyAfterEdit::Ask)
}

fn verification_agent_with_policy(fixture: &TestFixture, after_edit: VerifyAfterEdit) -> Agent {
    let mut config = crate::config::Config::empty();
    config.verification.after_edit = after_edit;
    Agent::builder(
        MockProvider::empty(),
        empty_registry(),
        empty_registry(),
        fixture.read_tracker.clone(),
        fixture.project_root.clone(),
    )
    .system_context(String::new())
    .config(Arc::new(config))
    .build()
    .unwrap()
}

fn command_result(exit_code: i32) -> ToolOutput {
    ToolOutput::Command {
        rendered: format!("exit code: {exit_code}"),
        stdout: String::new(),
        stderr: String::new(),
        exit_code: Some(exit_code),
        timed_out: false,
        truncation: None,
    }
}

fn command_failure(diagnostic: &str) -> ToolOutput {
    ToolOutput::Command {
        rendered: diagnostic.to_string(),
        stdout: String::new(),
        stderr: diagnostic.to_string(),
        exit_code: Some(1),
        timed_out: false,
        truncation: None,
    }
}

const RENDERER: &str = "node .agents/skills/verifier-web/checks/markdown.mjs";

fn renderer_agent(fixture: &TestFixture, check: &str) -> Agent {
    let mut agent = verification_agent(fixture);
    let mut config = crate::config::Config::empty();
    config.verification.test = Some(vec![check.into()]);
    agent.config = Arc::new(config);
    agent
}

#[tokio::test]
async fn project_checks_do_not_clear_a_different_failure_on_the_same_files() {
    use crate::agent::completion::{CompletionCheckEvidence, TaskCompletionContract};
    use crate::output::ToolExecutionStatus::{Failed, Succeeded};

    let fixture = TestFixture::new();
    let mut agent = verification_agent(&fixture);
    let mut config = crate::config::Config::empty();
    config.verification.test = Some(vec!["./first".into(), "./second".into()]);
    agent.config = Arc::new(config);
    agent.begin_completion_task(TaskCompletionContract::verification_action());
    for (command, code, status) in [("./first", 1, Failed), ("./second", 0, Succeeded)] {
        let arguments = serde_json::json!({"command": command});
        let call = test_tool_call(command, "bash", &arguments.to_string());
        agent
            .capture_pending_verification_bindings(std::slice::from_ref(&call))
            .await;
        agent
            .record_verification_tool_result(&call, &command_result(code), status)
            .await;
    }
    agent.revalidate_verification_for_delivery(0).await;
    let runs = agent.verification_runs();
    assert_eq!(runs.len(), 2);
    assert_eq!(runs[0].status, VerificationRunStatus::Failed);
    assert_eq!(runs[1].status, VerificationRunStatus::Passed);
    assert!(matches!(
        agent.completion_verification_evidence(),
        CompletionCheckEvidence::Blocked(_)
    ));
    let failure = agent.delivery_verification(0).unwrap();
    assert_eq!(failure.checks[0].command, "./first");
    assert_eq!(failure.checks[0].exit_code, Some(1));
    // The failure belongs to this task only. The history remains chronological.
    assert_eq!(agent.delivery_verification(1), Some(&runs[1]));
    assert!(agent.delivery_verification(2).is_none());
    assert_eq!(agent.verification_runs().last(), Some(&runs[1]));

    // A real repair and successful rerun supersede the failure. A passing
    // sibling must never revive an obsolete failure from different files.
    std::fs::write(fixture.project_root.join("fixed.py"), "ok = True\n").unwrap();
    for (id, command) in [("repaired", "./first"), ("confirmed", "./second")] {
        let arguments = serde_json::json!({"command": command});
        let call = test_tool_call(id, "bash", &arguments.to_string());
        agent
            .capture_pending_verification_bindings(std::slice::from_ref(&call))
            .await;
        agent
            .record_verification_tool_result(&call, &command_result(0), Succeeded)
            .await;
    }
    agent.revalidate_verification_for_delivery(0).await;
    assert_eq!(
        agent.completion_verification_evidence(),
        CompletionCheckEvidence::Satisfied
    );
    assert_eq!(
        agent.delivery_verification(0).unwrap().status,
        VerificationRunStatus::Passed
    );
}

#[tokio::test]
async fn file_tests_record_scoped_passes_without_replacing_configured_checks() {
    use crate::agent::completion::CompletionCheckEvidence;
    use crate::output::ToolExecutionStatus::Succeeded;

    let fixture = TestFixture::new();
    for (file, summary, suite) in [
        (
            "ruby -Ilib test/test_pages.rb",
            "# Running:\n..\nFinished in 0.001s, 2000 runs/s, 3000 assertions/s.\n\n2 runs, 3 assertions, 0 failures, 0 errors, 0 skips",
            "ruby smoke.rb",
        ),
        (
            "prove -l t/export.t",
            "t/export.t .. ok\nAll tests successful.\nFiles=1, Tests=3,  0 wallclock secs ( 0.02 CPU)\nResult: PASS",
            "prove -l",
        ),
    ] {
        let mut agent = renderer_agent(&fixture, suite);
        for (command, output) in [(file, summary), (suite, "")] {
            let args = serde_json::json!({"command": command});
            let id = if command == file { "file" } else { "suite" };
            let call = test_tool_call(id, "bash", &args.to_string());
            agent
                .capture_pending_verification_bindings(std::slice::from_ref(&call))
                .await;
            let mut result = command_result(0);
            if let ToolOutput::Command { stdout, .. } = &mut result {
                *stdout = output.into();
            }
            agent
                .record_verification_tool_result(&call, &result, Succeeded)
                .await;
            agent.revalidate_verification_for_delivery(0).await;
            let run = agent.verification_runs().last().unwrap();
            assert_eq!(run.status, VerificationRunStatus::Passed, "{command}");
            assert_eq!(run.checks[0].command, command);
            assert_eq!(
                agent.issue_verification_evidence() == CompletionCheckEvidence::Satisfied,
                command == suite,
                "{command}"
            );
        }
    }
}

#[tokio::test]
async fn a_masked_earlier_check_cannot_pass_or_be_replayed_as_a_whole_sequence() {
    use crate::output::ToolExecutionStatus::Succeeded;
    use VerificationCheckStatus::{Failed, Passed, Pending};

    let sequence = "go test ./a; go test ./b";
    let python = "python3 -B -m unittest tests.alpha; python3 -B -m unittest tests.beta";
    let mixed = "python3 -B -m unittest tests.alpha; node --test beta.cjs";
    let node_ok = "# tests 1\n# suites 0\n# pass 1\n# fail 0\n# skipped 0\n";
    let ok = "Ran 2 tests in 0.001s\nOK\n";
    let failure = "Ran 1 test in 0.002s\nFAILED (errors=1)\n";
    let a = "ok  \ta\t0.04s\n";
    let b = "ok  \tb\t(cached)\n";
    for (command, configured, stdout, stderr, expected) in [
        (mixed, None, node_ok, ok, Pending),
        (mixed, None, node_ok, failure, Failed),
        (sequence, None, "FAIL a\nok  \tb\t(cached)\n", "", Pending),
        (sequence, Some("go test ./b"), b, "", Pending),
        (sequence, Some(sequence), b, "", Passed),
        (
            "go test ./a && go test ./b",
            None,
            &format!("{a}{b}"),
            "",
            Passed,
        ),
        ("go test -run 'First;Second' ./a", None, a, "", Passed),
        ("echo setup; go test ./b", None, b, "", Passed),
        ("go test ./a; python3 -m unittest", None, ok, "", Pending),
        (python, None, ok, "", Pending),
        (python, None, &format!("{ok}{ok}"), "", Pending),
        (python, None, &format!("{failure}{ok}"), "", Failed),
    ] {
        let fixture = TestFixture::new();
        let mut agent = match configured {
            Some(check) => renderer_agent(&fixture, check),
            None => verification_agent(&fixture),
        };
        let args = serde_json::json!({"command": command});
        let call = test_tool_call("sequence", "bash", &args.to_string());
        agent
            .capture_pending_verification_bindings(std::slice::from_ref(&call))
            .await;
        let mut output = command_result(0);
        if let ToolOutput::Command {
            stdout: text,
            stderr: error,
            ..
        } = &mut output
        {
            *text = stdout.to_string();
            *error = stderr.to_string();
        }
        agent
            .record_verification_tool_result(&call, &output, Succeeded)
            .await;
        agent.revalidate_verification_for_delivery(0).await;
        let runs = agent.verification_runs();
        assert_eq!(runs[0].checks[0].status, expected, "{command}");
        // The worker and Finish both reduce their evidence through final_results_by.
        let results = crate::verification::final_results(runs);
        assert_eq!(results.is_empty(), expected == Pending, "{command}");
    }
}

#[tokio::test]
async fn the_latest_chain_failure_must_not_hide_behind_an_older_unrelated_pass() {
    use crate::agent::completion::{CompletionCheckEvidence, TaskCompletionContract};
    use crate::output::ToolExecutionStatus::{Failed, Succeeded};

    let fixture = TestFixture::new();
    let mut agent = verification_agent(&fixture);
    let mut config = crate::config::Config::empty();
    let other = "node other.mjs";
    config.verification.test = Some(vec![RENDERER.into(), other.into()]);
    agent.config = Arc::new(config);
    agent.begin_completion_task(TaskCompletionContract::verification_action());

    let combined = format!("{RENDERER} && git diff --check");
    for (id, command, status, exit) in [
        ("direct", RENDERER, Succeeded, 0),
        ("other", other, Succeeded, 0),
        ("recheck", combined.as_str(), Failed, 1),
        ("retry", RENDERER, Succeeded, 0),
    ] {
        let args = serde_json::json!({"command": command});
        let call = test_tool_call(id, "bash", &args.to_string());
        agent
            .capture_pending_verification_bindings(std::slice::from_ref(&call))
            .await;
        agent
            .record_verification_tool_result(&call, &command_result(exit), status)
            .await;
        agent.revalidate_verification_for_delivery(0).await;
        if matches!(id, "recheck" | "retry") {
            let passed = exit == 0;
            assert_eq!(
                agent.completion_verification_evidence() == CompletionCheckEvidence::Satisfied,
                passed,
                "{id}: {:?}",
                agent.verification_runs()
            );
            // TUI run_local_last and server save_report both consume the last run.
            let latest = agent.verification_runs().last().unwrap();
            assert_chain_outcome(latest, !passed);
            assert_eq!(latest.checks[0].tool_call_id.as_deref(), Some(id));
        }
    }
}

#[tokio::test]
async fn a_configured_check_before_diff_needs_a_success_and_the_original_files_and_folder() {
    use crate::agent::completion::CompletionCheckEvidence;
    use crate::output::ToolExecutionStatus::{Failed, Skipped, Succeeded};

    let fixture = TestFixture::new();
    fixture.create_file("other/markdown.js", "old");
    for (tail, cwd, exit, status, edit, expected) in [
        (
            "git diff --check && git diff",
            ".",
            0,
            Succeeded,
            false,
            true,
        ),
        ("git diff --check", ".", 0, Succeeded, false, true),
        ("git diff", ".", 0, Succeeded, false, true),
        ("git diff", ".", 1, Failed, false, false),
        ("git diff", ".", 1, Succeeded, false, false),
        ("git diff", ".", 0, Skipped, false, false),
        ("git diff", "other", 0, Succeeded, false, false),
        ("git diff", ".", 0, Succeeded, true, false),
    ] {
        let mut agent = renderer_agent(&fixture, RENDERER);
        let args = serde_json::json!({"command": format!("{RENDERER} && {tail}"), "workdir": cwd});
        let call = test_tool_call("review", "bash", &args.to_string());
        agent
            .capture_pending_verification_bindings(std::slice::from_ref(&call))
            .await;
        if edit {
            fixture.create_file("markdown.js", "changed");
        }
        agent
            .record_verification_tool_result(&call, &command_result(exit), status)
            .await;
        agent.revalidate_verification_for_delivery(0).await;
        assert_eq!(
            agent.issue_verification_evidence() == CompletionCheckEvidence::Satisfied,
            expected,
            "{args} exit {exit} status {status:?} edit {edit}: {:?}",
            agent.verification_runs()
        );
        if expected {
            let check = &agent.verification_runs()[0].checks[0];
            assert_eq!(check.command, RENDERER);
            assert_eq!(check.name, "Configured test 1");
            assert_eq!(check.binding, check.delivered_binding);
        }
    }
}

#[cfg(unix)]
mod background_check_before_diff {
    use super::*;
    use crate::agent::completion::CompletionCheckEvidence;
    use crate::background::{BackgroundTaskSnapshot, BackgroundTaskStatus};

    const CHECK: &str = "sh check.sh";
    const CHAIN: &str = "sh check.sh && git diff --check";

    async fn launch(fixture: &TestFixture, command: &str) -> (Agent, BackgroundTaskSnapshot) {
        let mut agent = renderer_agent(fixture, CHECK);
        let args = serde_json::json!({"command": command, "run_in_background": true});
        let call = test_tool_call("launch", "bash", &args.to_string());
        agent
            .capture_pending_verification_bindings(std::slice::from_ref(&call))
            .await;
        let task = agent
            .background_tasks
            .start(
                "/bin/sh",
                command,
                &fixture.project_root.canonicalize().unwrap(),
                30,
            )
            .await
            .unwrap();
        agent
            .background_tasks
            .attach_tool_call(&task.id, call.id.clone())
            .await
            .unwrap();
        agent
            .record_verification_tool_result(
                &call,
                &ToolOutput::BackgroundTaskStarted {
                    task_id: task.id.clone(),
                    message: "started".into(),
                },
                crate::output::ToolExecutionStatus::Started,
            )
            .await;
        agent
            .record_background_verification_results(std::slice::from_ref(&task))
            .await;
        assert!(
            agent.verification_runs().is_empty(),
            "a launch is not a pass"
        );
        let done = agent
            .background_tasks
            .wait_for_task(&task.id, std::time::Duration::from_secs(10))
            .await
            .unwrap();
        assert_ne!(done.status, BackgroundTaskStatus::Running);
        (agent, done)
    }

    #[tokio::test]
    async fn only_the_configured_prefix_earns_durable_credit_on_completion() {
        let fixture = TestFixture::new();
        init_repo(&fixture.project_root);
        fixture.create_file("check.sh", "exit 0\n");
        let (mut agent, done) = launch(&fixture, CHAIN).await;
        assert_eq!(done.status, BackgroundTaskStatus::Succeeded);
        agent.record_background_verification_results(&[done]).await;
        agent.revalidate_verification_for_delivery(0).await;
        assert_eq!(
            agent.issue_verification_evidence(),
            CompletionCheckEvidence::Satisfied
        );

        let store = crate::storage::test_utils::TestStorage::new().await;
        let session = store.start_session().await;
        store
            .storage
            .replace_verification_runs_snapshot(session, agent.verification_runs())
            .await
            .unwrap();
        let runs = store.storage.load_verification_runs(session).await.unwrap();
        assert_eq!(runs, agent.verification_runs());
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].status, VerificationRunStatus::Passed);
        assert_eq!(runs[0].checks.len(), 1);
        let check = &runs[0].checks[0];
        assert_eq!(check.command, CHECK);
        assert_eq!(check.tool_call_id.as_deref(), Some("launch"));
        assert!(matches!(
            check.binding,
            Some(VerificationBinding::Bound { .. })
        ));
        assert_eq!(check.binding, check.delivered_binding);
    }

    #[tokio::test]
    async fn a_failed_chain_does_not_assign_the_shell_exit_to_the_check() {
        let fixture = TestFixture::new();
        init_repo(&fixture.project_root);
        fixture.create_file("check.sh", "exit 5\n");
        let (mut agent, done) = launch(&fixture, CHAIN).await;
        assert_eq!(done.exit_code, Some(5));
        agent.record_background_verification_results(&[done]).await;
        let run = agent.verification_runs().last().unwrap();
        assert_eq!(run.status, VerificationRunStatus::Incomplete);
        assert_eq!(run.checks[0].command, CHECK);
        assert_eq!(run.checks[0].status, VerificationCheckStatus::Pending);
        assert_eq!(run.checks[0].exit_code, None);
        assert_chain_outcome(run, true);
    }

    #[tokio::test]
    async fn a_failed_chain_without_an_exit_code_is_not_a_completed_task() {
        let fixture = TestFixture::new();
        init_repo(&fixture.project_root);
        fixture.create_file("check.sh", "exit 5\n");
        let (mut agent, mut done) = launch(&fixture, CHAIN).await;
        assert_eq!(done.status, BackgroundTaskStatus::Failed);
        // Unix ExitStatus::code() returns None for a process killed by a signal.
        done.exit_code = None;
        assert!(!done.timed_out);
        agent.record_background_verification_results(&[done]).await;
        agent.revalidate_verification_for_delivery(0).await;
        let run = agent.verification_runs().last().unwrap();
        assert_eq!(run.status, VerificationRunStatus::Incomplete);
        assert_eq!(run.checks[0].status, VerificationCheckStatus::Pending);
        assert_eq!(run.checks[0].exit_code, None);
        assert_chain_outcome(run, true);
    }

    #[tokio::test]
    async fn stale_inputs_wrong_folder_stopped_or_masked_commands_cannot_pass() {
        let fixture = TestFixture::new();
        init_repo(&fixture.project_root);
        fixture.create_file("nested/main.py", "print(1)\n");
        for case in ["edit", "cwd", "stopped", "masked"] {
            let command = if case == "masked" {
                fixture.create_file("check.sh", "exit 1\n");
                "sh check.sh ; git diff --check"
            } else {
                fixture.create_file("check.sh", "exit 0\n");
                CHAIN
            };
            let (mut agent, mut done) = launch(&fixture, command).await;
            assert_eq!(done.status, BackgroundTaskStatus::Succeeded);
            match case {
                "edit" => {
                    fixture.create_file("check.sh", "exit 7\n");
                }
                "cwd" => done.cwd.push("nested"),
                "stopped" => done.status = BackgroundTaskStatus::Stopped,
                _ => {}
            }
            agent.record_background_verification_results(&[done]).await;
            agent.revalidate_verification_for_delivery(0).await;
            assert_ne!(
                agent.issue_verification_evidence(),
                CompletionCheckEvidence::Satisfied,
                "{case}"
            );
            assert!(
                agent
                    .verification_runs()
                    .iter()
                    .all(|run| run.status != VerificationRunStatus::Passed),
                "{case}"
            );
        }
    }
}

fn assert_chain_outcome(run: &crate::verification::VerificationRunRecord, failed: bool) {
    use crate::completion_report::{
        CompletionEvidenceSnapshot, CompletionStatus, classify_completion_status,
    };
    assert_eq!(
        run.terminal_reason_kind,
        failed.then_some(crate::verification::VerificationTerminalReason::CommandChainFailed),
    );
    if failed {
        assert_eq!(
            crate::completion_report::verification_freshness(run),
            crate::completion_report::CompletionVerificationFreshness::Blocked,
        );
    }
    assert_eq!(run.checks[0].terminal_reason_kind, None);
    let evidence = CompletionEvidenceSnapshot::default();
    for initial in [
        CompletionStatus::Completed,
        CompletionStatus::Unverified,
        CompletionStatus::Interrupted,
        CompletionStatus::BudgetExhausted,
    ] {
        let expected = if failed
            && matches!(
                initial,
                CompletionStatus::Completed | CompletionStatus::Unverified
            ) {
            CompletionStatus::Failed
        } else {
            initial
        };
        assert_eq!(
            classify_completion_status(initial, &evidence, Some(run), None),
            expected
        );
    }
}

#[tokio::test]
async fn check_before_diff_nonzero_is_a_failed_command_even_with_unattributed_exit() {
    use crate::output::ToolExecutionStatus::{Failed, Succeeded};
    let fixture = TestFixture::new();
    let mut agent = renderer_agent(&fixture, RENDERER);
    let command = format!("{RENDERER} && git diff --check");
    for (id, status, exit) in [("failed", Failed, 2), ("fixed", Succeeded, 0)] {
        let args = serde_json::json!({"command": command});
        let call = test_tool_call(id, "bash", &args.to_string());
        agent
            .capture_pending_verification_bindings(std::slice::from_ref(&call))
            .await;
        agent
            .record_verification_tool_result(&call, &command_result(exit), status)
            .await;
        agent.revalidate_verification_for_delivery(0).await;
        let latest = agent.verification_runs().last().unwrap();
        assert_chain_outcome(latest, exit != 0);
        assert_eq!(latest.checks[0].exit_code, (exit == 0).then_some(0));
    }
}

#[tokio::test]
async fn a_configured_check_before_diff_with_an_ambiguous_exit_needs_a_fresh_pass() {
    use crate::agent::completion::CompletionCheckEvidence;
    use crate::output::ToolExecutionStatus::{Failed, Succeeded};

    let fixture = TestFixture::new();
    let mut agent = renderer_agent(&fixture, RENDERER);
    let combined = format!("{RENDERER} && git diff --check");
    for (id, command, status, exit, expected) in [
        (
            "direct",
            RENDERER,
            Succeeded,
            0,
            VerificationRunStatus::Passed,
        ),
        (
            "ambiguous",
            combined.as_str(),
            Failed,
            1,
            VerificationRunStatus::Incomplete,
        ),
        (
            "rerun",
            RENDERER,
            Succeeded,
            0,
            VerificationRunStatus::Passed,
        ),
    ] {
        let args = serde_json::json!({"command": command});
        let call = test_tool_call(id, "bash", &args.to_string());
        agent
            .capture_pending_verification_bindings(std::slice::from_ref(&call))
            .await;
        agent
            .record_verification_tool_result(&call, &command_result(exit), status)
            .await;
        agent.revalidate_verification_for_delivery(0).await;
        let latest = agent.verification_runs().last().unwrap();
        assert_eq!(latest.status, expected, "{id}");
        assert_eq!(latest.checks[0].tool_call_id.as_deref(), Some(id));
        if id == "ambiguous" {
            // Neither the check nor Git can be blamed for the combined exit.
            assert_eq!(latest.checks[0].exit_code, None);
            assert_eq!(latest.checks[0].status, VerificationCheckStatus::Pending);
        }
        assert_eq!(
            agent.issue_verification_evidence() == CompletionCheckEvidence::Satisfied,
            expected == VerificationRunStatus::Passed,
            "{id}",
        );
    }
}

#[tokio::test]
async fn a_configured_check_before_diff_never_credits_a_different_or_skippable_command() {
    use crate::output::ToolExecutionStatus::Succeeded;

    let fixture = TestFixture::new();
    for (check, command) in [
        (RENDERER, format!("{RENDERER} --help && git diff")),
        (RENDERER, "node other.mjs && git diff".into()),
        (RENDERER, format!("true || {RENDERER} && git diff")),
        (RENDERER, format!("cd other && {RENDERER} && git diff")),
        (RENDERER, format!("{RENDERER} ; git diff")),
        (RENDERER, format!("{RENDERER} | git diff")),
        (RENDERER, format!("{RENDERER} || git diff")),
        (RENDERER, format!("{RENDERER} # && git diff")),
        (RENDERER, format!("{RENDERER} && git diff --output=file")),
        (RENDERER, format!("{RENDERER} && git diff --ext-diff")),
        (RENDERER, format!("{RENDERER} && git diff > file")),
        (RENDERER, format!("{RENDERER} && git diff && touch file")),
        (RENDERER, format!("{RENDERER} && git diff\ntrue")),
        (RENDERER, format!("{RENDERER} && time git diff")),
        ("! node x.mjs", "! node x.mjs && git diff".into()),
        ("coproc node x.mjs", "coproc node x.mjs && git diff".into()),
        ("node x.mjs #", "node x.mjs # && git diff".into()),
        (
            "node x.mjs && git diff --check",
            "node x.mjs && git diff".into(),
        ),
    ] {
        let mut agent = renderer_agent(&fixture, check);
        let args = serde_json::json!({ "command": command });
        let call = test_tool_call("review", "bash", &args.to_string());
        agent
            .capture_pending_verification_bindings(std::slice::from_ref(&call))
            .await;
        agent
            .record_verification_tool_result(&call, &command_result(0), Succeeded)
            .await;
        assert!(agent.verification_runs().is_empty(), "{command}");
    }
}

#[tokio::test]
async fn restricted_verification_binding_never_runs_repository_filters() {
    let fixture = TestFixture::new();
    crate::util::git::setup_test_clean_filter(&fixture.project_root);
    std::fs::write(
        fixture.project_root.join("Cargo.toml"),
        "[package]\nname='fixture'\nversion='0.1.0'\n",
    )
    .unwrap();
    let mut agent = verification_agent(&fixture);
    agent.workspace_trust = crate::workspace_trust::WorkspaceTrust::Restricted;
    let binding = agent
        .verification_workspace_binding(&fixture.project_root, "cargo test --locked")
        .await;
    let VerificationBinding::Bound { identity, .. } = &binding else {
        panic!("reading files is enough to bind a check: {binding:?}");
    };
    assert_eq!(identity.repository_root, None, "Git was not asked");
    let call = test_tool_call("verify-1", "bash", r#"{"command":"cargo test --locked"}"#);
    agent.capture_pending_verification_bindings(&[call]).await;
    assert_eq!(
        agent
            .verification
            .pending_verification_bindings
            .get("verify-1"),
        Some(&binding)
    );

    // A check that saw other files must not vouch for these.
    std::fs::write(fixture.project_root.join("lib.rs"), "fn later() {}\n").unwrap();
    let later = agent
        .verification_workspace_binding(&fixture.project_root, "cargo test --locked")
        .await;
    assert_ne!(binding, later);
    assert!(!fixture.project_root.join("clean-filter-ran").exists());
}

/// Models often rewrite files and test them in one command.
#[tokio::test]
async fn a_check_counts_for_the_edits_its_own_command_made() {
    for (after, expected, fresh) in [
        (None, VerificationRunStatus::Passed, true),
        (
            Some("perl -pi -e s/one/two/ test_a.py"),
            VerificationRunStatus::Stale,
            false,
        ),
    ] {
        let fixture = TestFixture::new();
        std::fs::write(
            fixture.project_root.join("test_a.py"),
            "import unittest\nclass A(unittest.TestCase):\n    def test_a(self):\n        self.assertTrue('old')\n",
        )
        .unwrap();
        fixture
            .permissions
            .add_session_rule("*", crate::permissions::Permission::Allow);
        let mut registry = ToolRegistry::new();
        registry.register(Arc::new(crate::tool::BashTool::new(
            fixture.project_root.clone(),
            fixture.permissions.clone(),
            fixture.read_tracker.clone(),
            fixture.interaction.clone(),
        )));
        let commands = [
            Some("perl -pi -e s/old/one/ test_a.py\necho checking\npython3 -m unittest -v"),
            after,
        ];
        let mut responses = commands
            .into_iter()
            .flatten()
            .enumerate()
            .map(|(index, command)| {
                Ok(StreamedResponse {
                    tool_calls: vec![test_tool_call(
                        &format!("call-{index}"),
                        "bash",
                        &serde_json::json!({ "command": command }).to_string(),
                    )],
                    ..StreamedResponse::default()
                })
            })
            .collect::<Vec<_>>();
        responses.extend((0..3).map(|_| {
            Ok(StreamedResponse {
                content: "done".to_string(),
                ..StreamedResponse::default()
            })
        }));
        let mut agent = Agent::builder(
            Box::new(MockProvider::new(responses)),
            Arc::new(registry),
            empty_registry(),
            fixture.read_tracker.clone(),
            fixture.project_root.clone(),
        )
        .system_context(String::new())
        .build()
        .unwrap();
        agent
            .run(
                "rename",
                CancellationToken::new(),
                Arc::new(CaptureSink::default()),
            )
            .await
            .unwrap();

        let run = agent
            .verification_runs()
            .iter()
            .find(|run| run.checks.iter().any(|check| check.tool_call_id.is_some()))
            .expect("the check was observed");
        assert_eq!(run.checks[0].command, "python3 -m unittest -v");
        assert_eq!(run.status, expected, "{run:?}");
        assert_eq!(run.observed_final_workspace, Some(fresh));
    }
}

/// A new project is untrusted, which is when its owner reviews most closely.
#[tokio::test]
async fn shell_edits_are_reported_before_the_project_is_trusted() {
    let fixture = TestFixture::new();
    crate::util::git::setup_test_clean_filter(&fixture.project_root);
    std::fs::write(fixture.project_root.join("edited.py"), "old\n").unwrap();
    let mut registry = ToolRegistry::new();
    registry.register(Arc::new(crate::tool::BashTool::new(
        fixture.project_root.clone(),
        fixture.permissions.clone(),
        fixture.read_tracker.clone(),
        fixture.interaction.clone(),
    )));
    let provider = MockProvider::new(vec![
        Ok(StreamedResponse {
            tool_calls: vec![test_tool_call(
                "call-1",
                "bash",
                r#"{"command":"perl -pi -e s/old/new/ edited.py"}"#,
            )],
            ..StreamedResponse::default()
        }),
        Ok(StreamedResponse {
            content: "done".to_string(),
            ..StreamedResponse::default()
        }),
    ]);
    let mut agent = Agent::builder(
        Box::new(provider),
        Arc::new(registry),
        empty_registry(),
        fixture.read_tracker.clone(),
        fixture.project_root.clone(),
    )
    .system_context(String::new())
    .workspace_trust(crate::workspace_trust::WorkspaceTrust::Restricted)
    .build()
    .unwrap();
    let sink = Arc::new(CaptureSink::default());
    agent
        .run("rename", CancellationToken::new(), sink.clone())
        .await
        .unwrap();

    let changes = sink.workspace_changes();
    assert_eq!(changes.len(), 1, "{changes:?}");
    assert_eq!(changes[0].0, ["edited.py"]);
    assert!(!fixture.project_root.join("clean-filter-ran").exists());
}

#[tokio::test]
async fn rewritten_cargo_test_produces_truthful_observed_verification() {
    for succeeds in [true, false] {
        let fixture = TestFixture::new();
        init_repo(&fixture.project_root);
        commit_file(
            &fixture.project_root,
            "Cargo.toml",
            "[package]\nname='verification-probe'\nversion='0.1.0'\nedition='2021'\n",
            "manifest",
        );
        std::fs::create_dir_all(fixture.project_root.join("src")).unwrap();
        commit_file(
            &fixture.project_root,
            "src/lib.rs",
            if succeeds {
                "#[test] fn passes() { assert!(true); }"
            } else {
                "#[test] fn fails() { assert!(false); }"
            },
            "test",
        );
        let bash = Arc::new(crate::tool::BashTool::new(
            fixture.project_root.clone(),
            fixture.permissions.clone(),
            fixture.read_tracker.clone(),
            fixture.interaction.clone(),
        ));
        let mut registry = ToolRegistry::new();
        registry.register(bash.clone());
        let mut agent = Agent::builder(
            MockProvider::empty(),
            Arc::new(registry),
            empty_registry(),
            fixture.read_tracker.clone(),
            fixture.project_root.clone(),
        )
        .system_context(String::new())
        .build()
        .unwrap();
        let args = serde_json::json!({"command": "cargo test --lib 2>&1 | tail -10"});
        let call = crate::provider::ToolCall {
            id: "real-cargo".into(),
            name: "bash".into(),
            arguments: args.to_string(),
        };
        agent
            .capture_pending_verification_bindings(std::slice::from_ref(&call))
            .await;
        let output = bash.execute(args).await.unwrap();
        let ToolOutput::Command {
            exit_code,
            rendered,
            ..
        } = &output
        else {
            panic!("expected command output");
        };
        assert!(
            rendered.contains("[Executed command: cargo test --lib]"),
            "{rendered}"
        );
        assert_eq!(*exit_code == Some(0), succeeds);
        let status = if succeeds {
            crate::output::ToolExecutionStatus::Succeeded
        } else {
            crate::output::ToolExecutionStatus::Failed
        };
        agent
            .record_verification_tool_result(&call, &output, status)
            .await;
        let run = agent
            .verification_runs()
            .last()
            .expect("check was recorded");
        assert_eq!(
            run.checks[0].status,
            if succeeds {
                VerificationCheckStatus::Passed
            } else {
                VerificationCheckStatus::Failed
            }
        );
    }
}

#[tokio::test]
async fn directly_requested_shell_check_requires_execution_and_fresh_workspace() {
    for (succeeds, policy, configured) in [
        (true, VerifyAfterEdit::Off, false),
        (false, VerifyAfterEdit::Off, false),
        (true, VerifyAfterEdit::On, false),
        (true, VerifyAfterEdit::Off, true),
    ] {
        let fixture = TestFixture::new();
        init_repo(&fixture.project_root);
        commit_file(
            &fixture.project_root,
            "check_task.sh",
            if succeeds { "exit 0\n" } else { "exit 7\n" },
            "check",
        );
        commit_file(&fixture.project_root, "source.rs", "before\n", "source");
        let bash = Arc::new(crate::tool::BashTool::new(
            fixture.project_root.clone(),
            fixture.permissions.clone(),
            fixture.read_tracker.clone(),
            fixture.interaction.clone(),
        ));
        let mut registry = ToolRegistry::new();
        registry.register(bash.clone());
        let mut config = crate::config::Config::empty();
        config.verification.after_edit = policy;
        if configured {
            config.verification.test = Some(vec!["sh ./check_task.sh".to_string()]);
        }
        let mut agent = Agent::builder(
            MockProvider::empty(),
            Arc::new(registry),
            empty_registry(),
            fixture.read_tracker.clone(),
            fixture.project_root.clone(),
        )
        .system_context(String::new())
        .config(Arc::new(config))
        .build()
        .unwrap();
        agent.begin_requested_shell_checks(
            "Implement the feature, and run sh check_task.sh before finishing.",
            None,
        );
        agent.self_review.arm(None, None);
        agent.verification.after_edit_verification_pending = true;
        let args = serde_json::json!({"command": "sh ./check_task.sh"});
        let call = crate::provider::ToolCall {
            id: "requested-check".into(),
            name: "bash".into(),
            arguments: args.to_string(),
        };
        agent
            .capture_pending_verification_bindings(std::slice::from_ref(&call))
            .await;
        let output = bash.execute(args).await.unwrap();
        let status = if succeeds {
            crate::output::ToolExecutionStatus::Succeeded
        } else {
            crate::output::ToolExecutionStatus::Failed
        };
        agent
            .record_verification_tool_result(&call, &output, status)
            .await;
        assert_eq!(
            agent.self_review.checks_run(),
            &[("sh ./check_task.sh".to_string(), succeeds)]
        );
        assert_eq!(
            agent.verification.after_edit_verification_pending,
            !succeeds || policy != VerifyAfterEdit::Off
        );
        agent.revalidate_verification_for_delivery(0).await;
        let run = agent.verification_runs().last().expect("check recorded");
        assert_eq!(
            run.status,
            if succeeds {
                VerificationRunStatus::Passed
            } else {
                VerificationRunStatus::Failed
            }
        );
        if succeeds {
            std::fs::write(fixture.project_root.join("source.rs"), "changed\n").unwrap();
            agent.revalidate_verification_for_delivery(0).await;
            assert_eq!(
                agent.verification_runs().last().unwrap().status,
                VerificationRunStatus::Stale
            );
        }
    }
}

#[tokio::test]
async fn requested_check_is_not_inferred_for_different_workdir_or_new_task() {
    let fixture = TestFixture::new();
    fixture.create_file("check_task.sh", "exit 0\n");
    std::fs::create_dir(fixture.project_root.join("other")).unwrap();
    let mut agent = verification_agent(&fixture);
    agent.begin_requested_shell_checks("Run sh check_task.sh", None);
    assert_eq!(
        agent.verification_kind_for_call("sh check_task.sh", r#"{"workdir":"other"}"#),
        None
    );
    assert_eq!(
        agent.verification_kind_for_call("sh check_task.sh", r#"{}"#),
        Some(VerificationKind::Test)
    );
    agent.begin_requested_shell_checks("continue", None);
    assert_eq!(
        agent.verification_kind_for_call("sh check_task.sh", r#"{}"#),
        Some(VerificationKind::Test)
    );
    agent.add_requested_shell_checks("Do not run commands now.");
    assert_eq!(
        agent.verification_kind_for_call("sh check_task.sh", r#"{}"#),
        None
    );
    agent.begin_requested_shell_checks("Run sh check_task.sh", None);
    agent.begin_requested_shell_checks("Explain the unrelated module", None);
    assert_eq!(
        agent.verification_kind_for_call("sh check_task.sh", r#"{}"#),
        None
    );
    agent.begin_requested_shell_checks("Run sh check_task.sh", Some("goal-1"));
    agent.begin_requested_shell_checks("What are you working on?", Some("goal-1"));
    assert_eq!(
        agent.verification_kind_for_call("sh check_task.sh", r#"{}"#),
        Some(VerificationKind::Test)
    );
    agent.begin_requested_shell_checks("continue", Some("goal-2"));
    assert_eq!(
        agent.verification_kind_for_call("sh check_task.sh", r#"{}"#),
        None
    );
    fixture.create_file("check_other.sh", "exit 0\n");
    agent.begin_inferred_completion_task(
        "Fix the feature and run sh check_task.sh and run sh check_other.sh",
    );
    agent.begin_requested_shell_checks(
        "Fix the feature and run sh check_task.sh and run sh check_other.sh",
        None,
    );
    assert_eq!(
        agent.verification_kind_for_call("sh check_task.sh", r#"{}"#),
        Some(VerificationKind::Test)
    );
    agent.begin_inferred_completion_task("Fix the feature and run sh check_task.sh and cargo test");
    agent.begin_requested_shell_checks(
        "Fix the feature and run sh check_task.sh and cargo test",
        None,
    );
    assert_eq!(
        agent.verification_kind_for_call("sh check_task.sh", r#"{}"#),
        Some(VerificationKind::Test)
    );
}

#[tokio::test]
async fn task_accepts_a_successful_directly_requested_check() {
    let fixture = TestFixture::new();
    init_repo(&fixture.project_root);
    commit_file(&fixture.project_root, "source.rs", "before\n", "source");
    commit_file(&fixture.project_root, "check_task.sh", "exit 0\n", "check");
    let bash = Arc::new(crate::tool::BashTool::new(
        fixture.project_root.clone(),
        fixture.permissions.clone(),
        fixture.read_tracker.clone(),
        fixture.interaction.clone(),
    ));
    let mut registry = ToolRegistry::new();
    registry.register(bash);
    let provider = MockProvider::new(vec![
        Ok(StreamedResponse {
            tool_calls: vec![test_tool_call(
                "edit",
                "bash",
                r#"{"command":"printf after > source.rs"}"#,
            )],
            ..StreamedResponse::default()
        }),
        Ok(StreamedResponse {
            tool_calls: vec![test_tool_call(
                "check",
                "bash",
                r#"{"command":"sh ./check_task.sh"}"#,
            )],
            ..StreamedResponse::default()
        }),
        Ok(StreamedResponse {
            content: "Done.".into(),
            ..StreamedResponse::default()
        }),
    ]);
    let mut agent = Agent::builder(
        Box::new(provider),
        Arc::new(registry),
        empty_registry(),
        fixture.read_tracker.clone(),
        fixture.project_root.clone(),
    )
    .system_context(String::new())
    .build()
    .unwrap();
    agent.set_self_review_mode(crate::self_review::SelfReviewMode::Off);

    let result = agent
        .run(
            "Fix source.rs and run sh check_task.sh before finishing.",
            CancellationToken::new(),
            Arc::new(StdoutSink),
        )
        .await
        .unwrap();
    assert_eq!(result, AgentRunResult::Completed("Done.".into()));
    assert_eq!(
        agent.verification_runs().last().unwrap().status,
        VerificationRunStatus::Passed,
        "records: {:#?}",
        agent.verification_runs()
    );
}

#[tokio::test]
async fn completion_requires_every_requested_script_and_separate_test_evidence() {
    use crate::agent::completion::CompletionCheckEvidence;

    let fixture = TestFixture::new();
    init_repo(&fixture.project_root);
    commit_file(&fixture.project_root, "source.rs", "source\n", "source");
    commit_file(&fixture.project_root, "check_task.sh", "exit 0\n", "check");
    let mut agent = verification_agent(&fixture);
    let prompt = "Fix the feature, run cargo test and sh check_task.sh.";
    agent.begin_inferred_completion_task(prompt);
    agent.begin_requested_shell_checks(prompt, None);

    let test = test_tool_call("test", "bash", r#"{"command":"cargo test"}"#);
    agent
        .capture_pending_verification_bindings(std::slice::from_ref(&test))
        .await;
    agent
        .record_verification_tool_result(
            &test,
            &command_result(0),
            crate::output::ToolExecutionStatus::Succeeded,
        )
        .await;
    agent.revalidate_verification_for_delivery(0).await;
    assert_eq!(
        agent.completion_verification_evidence(),
        CompletionCheckEvidence::Missing
    );

    let script = test_tool_call("script", "bash", r#"{"command":"sh check_task.sh"}"#);
    let mut script_only = verification_agent(&fixture);
    script_only.begin_inferred_completion_task(prompt);
    script_only.begin_requested_shell_checks(prompt, None);
    script_only
        .capture_pending_verification_bindings(std::slice::from_ref(&script))
        .await;
    script_only
        .record_verification_tool_result(
            &script,
            &command_result(0),
            crate::output::ToolExecutionStatus::Succeeded,
        )
        .await;
    script_only.revalidate_verification_for_delivery(0).await;
    assert_eq!(
        script_only.completion_verification_evidence(),
        CompletionCheckEvidence::Missing
    );
    agent
        .capture_pending_verification_bindings(std::slice::from_ref(&script))
        .await;
    agent
        .record_verification_tool_result(
            &script,
            &command_result(0),
            crate::output::ToolExecutionStatus::Succeeded,
        )
        .await;
    agent.revalidate_verification_for_delivery(0).await;
    assert_eq!(
        agent.completion_verification_evidence(),
        CompletionCheckEvidence::Satisfied
    );

    std::fs::write(fixture.project_root.join("source.rs"), "changed later\n").unwrap();
    agent.revalidate_verification_for_delivery(0).await;
    assert_eq!(
        agent.completion_verification_evidence(),
        CompletionCheckEvidence::Stale
    );
}

#[tokio::test]
async fn completion_rejects_missing_or_failed_requested_script() {
    use crate::agent::completion::CompletionCheckEvidence;

    let fixture = TestFixture::new();
    init_repo(&fixture.project_root);
    commit_file(&fixture.project_root, "check_one.sh", "exit 0\n", "one");
    commit_file(&fixture.project_root, "check_two.sh", "exit 1\n", "two");
    let mut agent = verification_agent(&fixture);
    let prompt = "Implement the feature and run sh check_one.sh and run sh check_two.sh.";
    agent.begin_inferred_completion_task(prompt);
    agent.begin_requested_shell_checks(prompt, None);
    for (id, command, exit_code) in [("one", "sh check_one.sh", 0), ("two", "sh check_two.sh", 1)] {
        let call = test_tool_call(
            id,
            "bash",
            &serde_json::json!({"command": command}).to_string(),
        );
        agent
            .capture_pending_verification_bindings(std::slice::from_ref(&call))
            .await;
        let status = if exit_code == 0 {
            crate::output::ToolExecutionStatus::Succeeded
        } else {
            crate::output::ToolExecutionStatus::Failed
        };
        agent
            .record_verification_tool_result(&call, &command_result(exit_code), status)
            .await;
        agent.revalidate_verification_for_delivery(0).await;
        let evidence = agent.completion_verification_evidence();
        if exit_code == 0 {
            assert_eq!(evidence, CompletionCheckEvidence::Missing);
        } else {
            assert!(
                matches!(evidence, CompletionCheckEvidence::Blocked(_)),
                "{evidence:?}"
            );
        }
    }
}

#[tokio::test]
async fn a_claim_of_passing_tests_needs_evidence_independent_of_the_prompt() {
    use crate::agent::completion::{CompletionGuardDisposition, CompletionGuardVerdict};

    let fixture = TestFixture::new();
    let mut agent = verification_agent(&fixture);
    for prompt in [
        "Odpal testy i podaj wynik.",
        "Puść testy.",
        "Przetestuj zmiany.",
        "Czy możesz uruchomić testy?",
        "Proszę o sprawdzenie.",
        "A completely unrelated prompt",
    ] {
        agent.begin_inferred_completion_task(prompt);
        let verdict = agent
            .completion_guard_verdict("Odpowiedź 2. Wszystkie testy przeszły.")
            .await;
        let CompletionGuardVerdict::Reject(failure) = verdict else {
            panic!("expected unverified result for {prompt}");
        };
        assert_eq!(
            failure.outcome,
            crate::agent::CompletionFailureOutcome::Unverified
        );
        let trace = agent.completion_guard_trace().expect("completion trace");
        assert_eq!(trace.disposition, CompletionGuardDisposition::Unverified);
        assert_eq!(trace.verification_is_unresolved(), Some(true));
        assert_eq!(trace.attempts.len(), 1);
        assert_eq!(trace.attempts[0].gaps, failure.gaps);
    }
    agent.begin_inferred_completion_task("Nie uruchamiaj testów. Wyjaśnij procedurę.");
    assert!(matches!(
        agent
            .completion_guard_verdict("Use the test command.")
            .await,
        CompletionGuardVerdict::Accept
    ));
    assert!(agent.unconfirmed_requested_verification().is_none());
}

#[tokio::test]
async fn only_current_passing_tests_can_confirm_a_claim() {
    use crate::agent::completion::{CompletionCheckEvidence, CompletionGuardVerdict};

    let fixture = TestFixture::new();
    init_repo(&fixture.project_root);
    commit_file(&fixture.project_root, "source.rs", "before\n", "baseline");
    let mut agent = verification_agent(&fixture);
    agent.begin_inferred_completion_task("Odpal testy");
    for (id, command) in [("build", "cargo check"), ("test", "cargo test")] {
        let call = test_tool_call(
            id,
            "bash",
            &serde_json::json!({"command": command}).to_string(),
        );
        agent
            .capture_pending_verification_bindings(std::slice::from_ref(&call))
            .await;
        agent
            .record_verification_tool_result(
                &call,
                &command_result(0),
                crate::output::ToolExecutionStatus::Succeeded,
            )
            .await;
        let verdict = agent.completion_guard_verdict("All tests passed.").await;
        let trace = agent.completion_guard_trace().expect("completion trace");
        let evidence = &trace.attempts.last().unwrap().evidence.verification;
        if id == "build" {
            assert!(matches!(verdict, CompletionGuardVerdict::Reject(_)));
            assert_eq!(evidence, &CompletionCheckEvidence::Missing);
        } else {
            assert!(matches!(verdict, CompletionGuardVerdict::Accept));
            assert_eq!(evidence, &CompletionCheckEvidence::Satisfied);
        }
    }

    assert!(agent.unconfirmed_requested_verification().is_none());
    std::fs::write(fixture.project_root.join("source.rs"), "after\n").unwrap();
    agent.revalidate_verification_for_delivery(0).await;
    assert!(agent.unconfirmed_requested_verification().is_some());
    assert!(matches!(
        agent.completion_guard_verdict("All tests passed.").await,
        CompletionGuardVerdict::Reject(_)
    ));
    let trace = agent.completion_guard_trace().expect("completion trace");
    assert_eq!(
        trace.attempts.last().unwrap().evidence.verification,
        CompletionCheckEvidence::Stale
    );
}

#[tokio::test]
async fn implicit_post_edit_check_does_not_change_delivery_status() {
    let fixture = TestFixture::new();
    let mut agent = verification_agent(&fixture);
    agent.begin_inferred_completion_task("Fix the feature.");
    agent.note_completion_workspace_mutation();
    assert!(agent.unconfirmed_requested_verification().is_none());
}

#[tokio::test]
async fn a_plan_for_work_with_tests_is_complete_without_them() {
    let fixture = TestFixture::new();
    let mut agent = verification_agent(&fixture);
    let goal = "Add a JSON output. Test each command and run cargo test.";
    for (mode, complete) in [(AgentMode::Planning, true), (AgentMode::Coding, false)] {
        agent.set_mode(mode);
        agent.begin_inferred_completion_task(goal);
        let verdict = agent
            .completion_guard_verdict("The plan is on the canvas.")
            .await;
        assert_eq!(
            matches!(
                verdict,
                crate::agent::completion::CompletionGuardVerdict::Accept
            ),
            complete,
            "{mode:?}"
        );
        assert_eq!(
            agent.unconfirmed_requested_verification().is_none(),
            complete,
            "{mode:?}"
        );
    }
}

#[tokio::test]
async fn missing_requested_checks_complete_but_stay_recorded_in_the_report() {
    let fixture = TestFixture::new();
    let mut agent = verification_agent(&fixture);
    let prompt = "Fix the feature, run cargo test and run sh check_task.sh.";
    agent.begin_inferred_completion_task(prompt);
    agent.begin_requested_shell_checks(prompt, None);
    let failure = agent
        .unconfirmed_requested_verification()
        .expect("unverified delivery");
    assert_eq!(
        failure.outcome,
        crate::agent::CompletionFailureOutcome::Unverified
    );
    assert_eq!(
        failure.gaps,
        vec![crate::agent::CompletionGap::VerificationMissing]
    );
    // Isolate the missing requested checks from the unobserved mutation.
    agent.note_completion_workspace_mutation();
    let verdict = agent.completion_guard_verdict("Done.").await;
    assert!(
        matches!(
            &verdict,
            crate::agent::completion::CompletionGuardVerdict::Accept
        ),
        "requested-check evidence must not fail an ordinary non-goal run: {verdict:?}"
    );
    let trace = agent.completion_guard_trace().expect("completion trace");
    assert_eq!(
        trace.verification_is_unresolved(),
        Some(true),
        "the completion report must still record the missing requested checks"
    );
}

#[tokio::test]
async fn requested_compile_only_check_is_build_evidence_not_a_test_pass() {
    use crate::agent::completion::CompletionCheckEvidence;

    let fixture = TestFixture::new();
    init_repo(&fixture.project_root);
    commit_file(&fixture.project_root, "source.rs", "source\n", "source");
    let mut agent = verification_agent(&fixture);
    let prompt = "Run cargo test --no-run and report the result; do not run the tests.";
    agent.begin_inferred_completion_task(prompt);
    agent.begin_requested_shell_checks(prompt, None);
    let call = test_tool_call(
        "compile",
        "bash",
        r#"{"command":"cargo test --no-run 2>&1"}"#,
    );
    assert_eq!(
        agent.verification_kind_for_call("cargo test --no-run 2>&1", &call.arguments),
        Some(VerificationKind::Build)
    );
    agent
        .capture_pending_verification_bindings(std::slice::from_ref(&call))
        .await;
    agent
        .record_verification_tool_result(
            &call,
            &command_result(0),
            crate::output::ToolExecutionStatus::Succeeded,
        )
        .await;
    agent.revalidate_verification_for_delivery(0).await;
    assert_eq!(
        agent.verification_runs().last().unwrap().kind,
        VerificationKind::Build
    );
    assert_eq!(
        agent.completion_verification_evidence(),
        CompletionCheckEvidence::Satisfied
    );

    let mut tests_requested = verification_agent(&fixture);
    tests_requested.begin_inferred_completion_task("Run cargo test.");
    tests_requested.begin_requested_shell_checks("Run cargo test.", None);
    assert_eq!(
        tests_requested.verification_kind_for_call("cargo test --no-run", &call.arguments),
        None
    );
    assert_eq!(
        tests_requested.completion_verification_evidence(),
        CompletionCheckEvidence::Missing
    );
}

#[tokio::test]
async fn foreground_profile_checks_feed_self_review_and_verification_evidence() {
    let fixture = TestFixture::new();
    std::fs::write(
        fixture.project_root.join("Cargo.toml"),
        "[package]\nname='review-evidence'\nversion='0.1.0'\n",
    )
    .unwrap();
    let mut agent = verification_agent(&fixture);
    agent.set_self_review_mode(crate::self_review::SelfReviewMode::On);
    agent.arm_self_review_for_coding_task("change code").await;

    agent
        .record_verification_tool_result(
            &crate::provider::ToolCall {
                id: "check-1".to_string(),
                name: "bash".to_string(),
                arguments: r#"{"command":"cargo test"}"#.to_string(),
            },
            &command_result(0),
            crate::output::ToolExecutionStatus::Succeeded,
        )
        .await;
    agent
        .record_verification_tool_result(
            &crate::provider::ToolCall {
                id: "not-a-check".to_string(),
                name: "bash".to_string(),
                arguments: r#"{"command":"git status --short"}"#.to_string(),
            },
            &command_result(0),
            crate::output::ToolExecutionStatus::Succeeded,
        )
        .await;

    assert_eq!(
        agent.self_review.checks_run(),
        &[("cargo test".to_string(), true)]
    );
    assert_eq!(agent.verification_runs().len(), 1);
    let run = &agent.verification_runs()[0];
    assert_eq!(run.status, VerificationRunStatus::Passed);
    assert_eq!(run.kind, VerificationKind::Test);
    assert_eq!(run.checks[0].tool_call_id.as_deref(), Some("check-1"));
    assert_eq!(run.observed_final_workspace, Some(true));

    agent.note_typed_verification_worthy_mutation(vec!["src/lib.rs".to_string()]);
    let run = &agent.verification_runs()[0];
    assert_eq!(run.status, VerificationRunStatus::Stale);
    assert_eq!(run.observed_final_workspace, Some(false));
    assert_eq!(
        run.workspace_changes_after_last_check,
        ["src/lib.rs".to_string()]
    );
}

#[tokio::test]
async fn language_inputs_expire_known_checks_after_edits() {
    let fixture = TestFixture::new();
    for (command, path) in [
        ("npm test", "lib/total.mjs"),
        ("rake test", "lib/total.rb"),
        ("make test", "include/total.hh"),
        ("sh test.sh", "total.bash"),
    ] {
        fixture.create_file(path, "initial");
        let mut agent = renderer_agent(&fixture, command);
        let args = serde_json::json!({"command": command});
        let call = test_tool_call("check", "bash", &args.to_string());
        // A silent Make target provides no evidence that the recipe ran.
        let result = if command == "make test" {
            make_recipe_result(0)
        } else {
            command_result(0)
        };
        agent
            .record_verification_tool_result(
                &call,
                &result,
                crate::output::ToolExecutionStatus::Succeeded,
            )
            .await;
        assert_eq!(
            agent.verification_runs()[0].status,
            VerificationRunStatus::Passed
        );

        fixture.create_file(path, "changed");
        agent.note_typed_verification_worthy_mutation(vec![path.into()]);
        let run = &agent.verification_runs()[0];
        assert_eq!(
            run.status,
            VerificationRunStatus::Stale,
            "{command} after editing {path}"
        );
        assert_eq!(run.workspace_changes_after_last_check, [path]);
    }
}

#[tokio::test]
async fn documentation_only_mutation_keeps_passed_verification_fresh_and_unarmed() {
    use crate::agent::completion::CompletionCheckEvidence;

    let fixture = TestFixture::new();
    std::fs::write(
        fixture.project_root.join("Cargo.toml"),
        "[package]\nname='doc-only'\nversion='0.1.0'\n",
    )
    .unwrap();
    let mut agent = verification_agent_with_policy(&fixture, VerifyAfterEdit::On);
    agent.reset_after_edit_verification();
    agent.arm_self_review_for_coding_task("change code").await;
    agent
        .record_verification_tool_result(
            &crate::provider::ToolCall {
                id: "check-1".to_string(),
                name: "bash".to_string(),
                arguments: r#"{"command":"cargo test"}"#.to_string(),
            },
            &command_result(0),
            crate::output::ToolExecutionStatus::Succeeded,
        )
        .await;
    assert_eq!(
        agent.verification_runs()[0].status,
        VerificationRunStatus::Passed
    );

    agent.note_typed_verification_worthy_mutation(vec!["docs/timing.md".to_string()]);

    let run = &agent.verification_runs()[0];
    assert_eq!(run.status, VerificationRunStatus::Passed);
    assert!(run.workspace_changes_after_last_check.is_empty());
    assert_eq!(
        agent.completion_verification_evidence(),
        CompletionCheckEvidence::NotRequired
    );
    let sink: SharedSink = Arc::new(StdoutSink);
    assert!(
        !agent
            .maybe_verify_after_edit(&sink, CancellationToken::new())
            .await
    );

    // A source mutation still invalidates the same evidence.
    agent.note_typed_verification_worthy_mutation(vec!["src/lib.rs".to_string()]);
    assert_eq!(
        agent.verification_runs()[0].status,
        VerificationRunStatus::Stale
    );
    assert_eq!(
        agent.completion_verification_evidence(),
        CompletionCheckEvidence::Stale
    );
}

#[tokio::test]
async fn manual_and_automatic_checks_populate_the_same_evidence_fields() {
    let fixture = TestFixture::new();
    init_repo(&fixture.project_root);
    commit_file(
        &fixture.project_root,
        "Cargo.toml",
        "[workspace]\n",
        "baseline",
    );
    let call = crate::provider::ToolCall {
        id: "check".to_string(),
        name: "bash".to_string(),
        arguments: r#"{"command":"cargo test --locked"}"#.to_string(),
    };
    let mut manual = verification_agent(&fixture);
    manual
        .record_verification_tool_result(
            &call,
            &command_result(0),
            crate::output::ToolExecutionStatus::Succeeded,
        )
        .await;
    manual.revalidate_verification_for_delivery(0).await;

    let mut automatic = verification_agent(&fixture);
    automatic
        .begin_verification_run(
            VerificationKind::Test,
            &[VerificationCheck {
                name: "Rust tests".to_string(),
                command: "cargo test --locked".to_string(),
            }],
            "verify",
        )
        .await;
    automatic
        .record_verification_tool_result(
            &call,
            &command_result(0),
            crate::output::ToolExecutionStatus::Succeeded,
        )
        .await;
    let outcome: anyhow::Result<AgentRunResult> =
        Ok(AgentRunResult::Completed("verified".to_string()));
    automatic.finish_verification_run(&outcome).await;

    for check in [
        &manual.verification_runs()[0].checks[0],
        &automatic.verification_runs()[0].checks[0],
    ] {
        assert_eq!(check.status, VerificationCheckStatus::Passed);
        assert_eq!(check.attempt_count, 1);
        assert_eq!(check.attempt_timestamps_ms.len(), 1);
        assert!(matches!(
            check.binding.as_ref(),
            Some(VerificationBinding::Bound { .. })
        ));
        assert!(matches!(
            check.delivered_binding.as_ref(),
            Some(VerificationBinding::Bound { .. })
        ));
        assert!(check.terminal_reason_kind.is_none());
    }
}

fn model_tool_response(
    id: &str,
    name: &str,
    arguments: &str,
) -> crate::provider::ProviderResult<StreamedResponse> {
    Ok(StreamedResponse {
        tool_calls: vec![test_tool_call(id, name, arguments)],
        terminal: crate::provider::StreamTerminal::Completed(crate::provider::FinishReason::Stop),
        ..StreamedResponse::default()
    })
}

fn model_finished_response(content: &str) -> crate::provider::ProviderResult<StreamedResponse> {
    Ok(StreamedResponse {
        content: content.to_string(),
        terminal: crate::provider::StreamTerminal::Completed(crate::provider::FinishReason::Stop),
        ..StreamedResponse::default()
    })
}

struct VerificationBashTool;

#[async_trait]
impl Tool for VerificationBashTool {
    fn name(&self) -> &str {
        "bash"
    }

    fn description(&self) -> &str {
        "verification bash stub"
    }

    fn parameters_schema(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "required": ["command"],
            "properties": {"command": {"type": "string"}},
            "additionalProperties": false
        })
    }

    fn parallel_policy(&self) -> crate::tool::ParallelPolicy {
        crate::tool::ParallelPolicy::Serialized
    }

    async fn execute(&self, _args: serde_json::Value) -> anyhow::Result<ToolOutput> {
        Ok(command_result(0))
    }
}

struct ScriptedVerificationBashTool {
    results: StdMutex<VecDeque<ToolOutput>>,
}

struct RecoveryReasoningProvider {
    responses: Mutex<VecDeque<crate::provider::ProviderResult<StreamedResponse>>>,
    options: Arc<Mutex<Vec<crate::provider::ProviderRequestOptions>>>,
    reasoning: ReasoningSelection,
    reasoning_escalation: Option<ReasoningSelection>,
}

impl RecoveryReasoningProvider {
    fn new(responses: Vec<crate::provider::ProviderResult<StreamedResponse>>) -> Self {
        Self {
            responses: Mutex::new(responses.into()),
            options: Arc::new(Mutex::new(Vec::new())),
            reasoning: ReasoningSelection::Medium,
            reasoning_escalation: Some(ReasoningSelection::High),
        }
    }

    fn with_reasoning(
        responses: Vec<crate::provider::ProviderResult<StreamedResponse>>,
        reasoning: ReasoningSelection,
    ) -> Self {
        Self {
            responses: Mutex::new(responses.into()),
            options: Arc::new(Mutex::new(Vec::new())),
            reasoning,
            reasoning_escalation: None,
        }
    }

    fn options(&self) -> Arc<Mutex<Vec<crate::provider::ProviderRequestOptions>>> {
        self.options.clone()
    }
}

#[async_trait]
impl Provider for RecoveryReasoningProvider {
    fn reasoning(&self) -> ReasoningSelection {
        self.reasoning
    }

    fn reasoning_escalation(&self) -> Option<ReasoningSelection> {
        self.reasoning_escalation
    }

    async fn chat_stream_with_context(
        &self,
        _messages: &[ChatCompletionRequestMessage],
        _tools: &[ChatCompletionTool],
        options: crate::provider::ProviderRequestOptions,
        _context: &crate::provider::ProviderRequestContext,
        _cancellation_token: CancellationToken,
        _sink: SharedSink,
    ) -> crate::provider::ProviderResult<StreamedResponse> {
        self.options.lock().await.push(options);
        self.responses.lock().await.pop_front().ok_or_else(|| {
            crate::provider::ProviderFailure::configuration(
                "recovery provider response script exhausted",
            )
        })?
    }
}

struct RepairingWriteTool {
    project_root: PathBuf,
    repair_count: StdMutex<u32>,
}

struct ReviewableWriteTool {
    project_root: PathBuf,
    writes: StdMutex<u32>,
}

#[async_trait]
impl Tool for ReviewableWriteTool {
    fn name(&self) -> &str {
        "write"
    }

    fn description(&self) -> &str {
        "scripted reviewable mutation"
    }

    fn parameters_schema(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "required": ["path"],
            "properties": {"path": {"type": "string"}},
            "additionalProperties": false
        })
    }

    async fn execute(&self, _args: serde_json::Value) -> anyhow::Result<ToolOutput> {
        let write = {
            let mut writes = self
                .writes
                .lock()
                .map_err(|_| anyhow::anyhow!("reviewable write count lock poisoned"))?;
            *writes = writes.saturating_add(1);
            *writes
        };
        let path = self.project_root.join("src.rs");
        let old = tokio::fs::read_to_string(&path).await?;
        let mut new = (0..20)
            .map(|index| format!("fn changed_{index}() {{}}\n"))
            .collect::<String>();
        if write > 1 {
            new.push_str("fn repaired_after_review() {}\n");
        }
        tokio::fs::write(&path, &new).await?;
        Ok(ToolOutput::Edit {
            summary: "wrote reviewable change".to_string(),
            diff: crate::diff::build_file_diff("src.rs".to_string(), Some(&old), &new),
        })
    }
}

#[async_trait]
impl Tool for RepairingWriteTool {
    fn name(&self) -> &str {
        "write"
    }

    fn description(&self) -> &str {
        "scripted recovery mutation"
    }

    fn parameters_schema(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {},
            "additionalProperties": false
        })
    }

    async fn execute(&self, _args: serde_json::Value) -> anyhow::Result<ToolOutput> {
        let repair = {
            let mut count = self
                .repair_count
                .lock()
                .map_err(|_| anyhow::anyhow!("repair count lock poisoned"))?;
            *count = count.saturating_add(1);
            *count
        };
        let path = self.project_root.join("src.rs");
        let old = tokio::fs::read_to_string(&path).await?;
        let new = format!("repair {repair}\n");
        tokio::fs::write(path, &new).await?;
        Ok(ToolOutput::Edit {
            summary: "applied focused repair".to_string(),
            diff: crate::diff::build_file_diff("src.rs".to_string(), Some(&old), &new),
        })
    }
}

#[async_trait]
impl Tool for ScriptedVerificationBashTool {
    fn effect_policy(&self) -> crate::tool::ToolEffectPolicy {
        crate::tool::ToolEffectPolicy::SelfAuthorized
    }

    fn name(&self) -> &str {
        "bash"
    }

    fn description(&self) -> &str {
        "scripted verification bash stub"
    }

    fn parameters_schema(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "required": ["command"],
            "properties": {
                "command": {"type": "string"},
                "workdir": {"type": "string"},
                "timeout": {"type": "integer"}
            },
            "additionalProperties": false
        })
    }

    fn parallel_policy(&self) -> crate::tool::ParallelPolicy {
        crate::tool::ParallelPolicy::Serialized
    }

    async fn execute(&self, _args: serde_json::Value) -> anyhow::Result<ToolOutput> {
        self.results
            .lock()
            .map_err(|_| anyhow::anyhow!("scripted verification result lock poisoned"))?
            .pop_front()
            .ok_or_else(|| anyhow::anyhow!("scripted verification result exhausted"))
    }
}

fn mutation_and_verification_registry() -> Arc<ToolRegistry> {
    let mut registry = ToolRegistry::new();
    registry.register(Arc::new(MockTool::new("write", "ok")));
    registry.register(Arc::new(VerificationBashTool));
    Arc::new(registry)
}

fn review_and_verification_registry(project_root: PathBuf) -> Arc<ToolRegistry> {
    let mut registry = ToolRegistry::new();
    registry.register(Arc::new(ReviewableWriteTool {
        project_root,
        writes: StdMutex::new(0),
    }));
    registry.register(Arc::new(VerificationBashTool));
    Arc::new(registry)
}

fn scripted_verification_registry(results: Vec<ToolOutput>) -> Arc<ToolRegistry> {
    let mut registry = ToolRegistry::new();
    registry.register(Arc::new(ScriptedVerificationBashTool {
        results: StdMutex::new(results.into()),
    }));
    Arc::new(registry)
}

fn recovery_verification_registry(
    project_root: PathBuf,
    results: Vec<ToolOutput>,
) -> Arc<ToolRegistry> {
    let mut registry = ToolRegistry::new();
    registry.register(Arc::new(ScriptedVerificationBashTool {
        results: StdMutex::new(results.into()),
    }));
    registry.register(Arc::new(RepairingWriteTool {
        project_root,
        repair_count: StdMutex::new(0),
    }));
    Arc::new(registry)
}

#[tokio::test]
async fn verification_records_exact_bash_result_and_final_workspace_freshness() {
    let fixture = TestFixture::new();
    init_repo(&fixture.project_root);
    commit_file(
        &fixture.project_root,
        "src.rs",
        "fn baseline() {}\n",
        "baseline",
    );
    let mut agent = verification_agent(&fixture);
    let checks = vec![VerificationCheck {
        name: "Rust tests".to_string(),
        command: "cargo test --locked".to_string(),
    }];
    agent
        .begin_verification_run(VerificationKind::Test, &checks, "verify")
        .await;
    agent
        .record_verification_tool_result(
            &crate::provider::ToolCall {
                id: "call-test".to_string(),
                name: "bash".to_string(),
                arguments: r#"{"command":"cargo test --locked"}"#.to_string(),
            },
            &command_result(0),
            crate::output::ToolExecutionStatus::Succeeded,
        )
        .await;
    let outcome: anyhow::Result<AgentRunResult> =
        Ok(AgentRunResult::Completed("passed".to_string()));
    agent.finish_verification_run(&outcome).await;

    let run = agent.verification_runs().last().unwrap();
    assert_eq!(run.status, VerificationRunStatus::Passed);
    assert_eq!(run.observed_final_workspace, Some(true));
    assert_eq!(run.checks[0].status, VerificationCheckStatus::Passed);
    assert_eq!(run.checks[0].tool_call_id.as_deref(), Some("call-test"));
}

#[tokio::test]
async fn verification_marks_a_passed_check_stale_after_a_later_workspace_change() {
    let fixture = TestFixture::new();
    init_repo(&fixture.project_root);
    commit_file(
        &fixture.project_root,
        "src.rs",
        "fn baseline() {}\n",
        "baseline",
    );
    let mut agent = verification_agent(&fixture);
    let checks = vec![VerificationCheck {
        name: "Rust build".to_string(),
        command: "cargo build --locked".to_string(),
    }];
    agent
        .begin_verification_run(VerificationKind::Build, &checks, "verify")
        .await;
    agent
        .record_verification_tool_result(
            &crate::provider::ToolCall {
                id: "call-build".to_string(),
                name: "bash".to_string(),
                arguments: r#"{"command":"cargo build --locked"}"#.to_string(),
            },
            &command_result(0),
            crate::output::ToolExecutionStatus::Succeeded,
        )
        .await;
    std::fs::write(fixture.project_root.join("src.rs"), "fn changed() {}\n").unwrap();
    let outcome: anyhow::Result<AgentRunResult> =
        Ok(AgentRunResult::Completed("passed".to_string()));
    agent.finish_verification_run(&outcome).await;

    let run = agent.verification_runs().last().unwrap();
    assert_eq!(run.status, VerificationRunStatus::Stale);
    assert_eq!(run.observed_final_workspace, Some(false));
    assert_eq!(run.workspace_changes_after_last_check, ["src.rs"]);
}

#[tokio::test]
async fn active_mutation_reopens_earlier_passes_for_the_final_gate() {
    let fixture = TestFixture::new();
    init_repo(&fixture.project_root);
    let mut agent = verification_agent(&fixture);
    let checks = vec![
        VerificationCheck {
            name: "Compile".to_string(),
            command: "cargo check".to_string(),
        },
        VerificationCheck {
            name: "Tests".to_string(),
            command: "cargo test".to_string(),
        },
    ];
    agent
        .begin_verification_run(VerificationKind::Test, &checks, "verify")
        .await;
    let call = |id: &str, command: &str| crate::provider::ToolCall {
        id: id.to_string(),
        name: "bash".to_string(),
        arguments: serde_json::json!({"command": command}).to_string(),
    };

    agent
        .record_verification_tool_result(
            &call("compile-before-repair", "cargo check"),
            &command_result(0),
            crate::output::ToolExecutionStatus::Succeeded,
        )
        .await;
    std::fs::write(fixture.project_root.join("src.rs"), "repair\n").unwrap();
    agent.note_typed_verification_worthy_mutation(vec!["src.rs".to_string()]);
    assert_eq!(
        agent.verification_runs().last().unwrap().checks[0].status,
        VerificationCheckStatus::Pending
    );

    for (id, command) in [
        ("tests-after-repair", "cargo test"),
        ("compile-final", "cargo check"),
    ] {
        agent
            .record_verification_tool_result(
                &call(id, command),
                &command_result(0),
                crate::output::ToolExecutionStatus::Succeeded,
            )
            .await;
    }
    let outcome: anyhow::Result<AgentRunResult> =
        Ok(AgentRunResult::Completed("verified".to_string()));
    agent.finish_verification_run(&outcome).await;

    let run = agent.verification_runs().last().unwrap();
    assert_eq!(run.status, VerificationRunStatus::Passed);
    assert_eq!(run.checks[0].attempt_count, 2);
    assert_eq!(run.checks[1].attempt_count, 1);
    assert_eq!(run.observed_final_workspace, Some(true));
    assert!(!agent.verification.after_edit_verification_pending);
}

#[tokio::test]
async fn delivery_revalidation_ignores_unrelated_untracked_notes_but_not_config() {
    let fixture = TestFixture::new();
    init_repo(&fixture.project_root);
    commit_file(
        &fixture.project_root,
        "Cargo.toml",
        "[workspace]\n",
        "baseline",
    );
    let mut agent = verification_agent(&fixture);
    let call = crate::provider::ToolCall {
        id: "call-test".to_string(),
        name: "bash".to_string(),
        arguments: r#"{"command":"cargo test --locked"}"#.to_string(),
    };
    agent
        .record_verification_tool_result(
            &call,
            &command_result(0),
            crate::output::ToolExecutionStatus::Succeeded,
        )
        .await;

    std::fs::write(fixture.project_root.join("notes.md"), "unrelated").unwrap();
    agent.revalidate_verification_for_delivery(0).await;
    assert_eq!(
        agent.verification_runs()[0].status,
        VerificationRunStatus::Passed
    );

    std::fs::create_dir(fixture.project_root.join(".cargo")).unwrap();
    std::fs::write(
        fixture.project_root.join(".cargo/config.toml"),
        "[build]\nrustflags = []\n",
    )
    .unwrap();
    agent.revalidate_verification_for_delivery(0).await;
    assert_eq!(
        agent.verification_runs()[0].status,
        VerificationRunStatus::Stale
    );
}

#[tokio::test]
async fn delivery_revalidation_binds_failed_checks_without_turning_them_into_passes() {
    let fixture = TestFixture::new();
    init_repo(&fixture.project_root);
    commit_file(
        &fixture.project_root,
        "Cargo.toml",
        "[workspace]\n",
        "baseline",
    );
    let mut agent = verification_agent(&fixture);
    agent
        .record_verification_tool_result(
            &crate::provider::ToolCall {
                id: "failed-check".to_string(),
                name: "bash".to_string(),
                arguments: r#"{"command":"cargo test --locked"}"#.to_string(),
            },
            &command_failure("error: broken test"),
            crate::output::ToolExecutionStatus::Failed,
        )
        .await;

    agent.revalidate_verification_for_delivery(0).await;
    let run = &agent.verification_runs()[0];
    assert_eq!(run.status, VerificationRunStatus::Failed);
    assert_eq!(run.observed_final_workspace, Some(true));
    assert!(run.checks[0].delivered_binding.is_some());

    std::fs::write(
        fixture.project_root.join("Cargo.toml"),
        "[workspace]\nmembers = []\n",
    )
    .unwrap();
    agent.revalidate_verification_for_delivery(0).await;
    let run = &agent.verification_runs()[0];
    assert_eq!(run.status, VerificationRunStatus::Failed);
    assert_eq!(run.observed_final_workspace, Some(false));
}

#[tokio::test]
async fn failed_project_check_is_a_finding_only_for_an_unchanged_question() {
    use crate::agent::completion::CompletionGuardVerdict;
    use crate::completion_report::CompletionStatus::{Completed, Failed};

    for (prompt, edited, expected) in [
        ("explain @src/parser.py", false, Completed),
        ("explain @src/parser.py", true, Failed),
        ("Fix the parser", true, Failed),
        ("Run the tests", false, Failed),
        ("Make the tests pass", false, Failed),
        ("Ensure all checks pass", false, Failed),
    ] {
        let fixture = TestFixture::new();
        fixture.create_file("src/parser.py", "def parse(s): return s\n");
        let agent = Arc::new(Mutex::new(verification_agent(&fixture)));
        let report = crate::tui::task::resumed_completion_report(agent.clone(), async move {
            let mut agent = agent.lock().await;
            agent.begin_inferred_completion_task(prompt);
            agent.note_completion_action();
            if edited {
                agent.note_completion_workspace_mutation();
            }
            let call = test_tool_call(
                "tests",
                "bash",
                r#"{"command":"python3 -m unittest discover -s tests -v"}"#,
            );
            agent
                .capture_pending_verification_bindings(std::slice::from_ref(&call))
                .await;
            agent
                .record_verification_tool_result(
                    &call,
                    &command_failure("Ran 2 tests in 0.001s\n\nFAILED (failures=1)"),
                    crate::output::ToolExecutionStatus::Failed,
                )
                .await;
            let verdict = agent
                .completion_guard_verdict("The parser keeps whitespace. One test failed.")
                .await;
            assert_eq!(verdict, CompletionGuardVerdict::Accept, "{prompt}");
        })
        .await;
        assert_eq!(report.status, expected, "{prompt} (edited={edited})");
        let run = report.verification.unwrap();
        assert_eq!(run.status, VerificationRunStatus::Failed);
        assert_eq!(run.checks[0].status, VerificationCheckStatus::Failed);
        assert_eq!(run.checks[0].exit_code, Some(1));
    }
}

#[tokio::test]
async fn verification_failure_wins_over_an_incomplete_agent_summary() {
    let fixture = TestFixture::new();
    init_repo(&fixture.project_root);
    let mut agent = verification_agent(&fixture);
    let checks = vec![VerificationCheck {
        name: "Go tests".to_string(),
        command: "go test ./...".to_string(),
    }];
    agent
        .begin_verification_run(VerificationKind::Test, &checks, "verify")
        .await;
    agent
        .record_verification_tool_result(
            &crate::provider::ToolCall {
                id: "call-go".to_string(),
                name: "bash".to_string(),
                arguments: r#"{"command":"go test ./..."}"#.to_string(),
            },
            &command_result(1),
            crate::output::ToolExecutionStatus::Failed,
        )
        .await;
    let outcome: anyhow::Result<AgentRunResult> = Ok(AgentRunResult::Completed("done".to_string()));
    agent.finish_verification_run(&outcome).await;

    let run = agent.verification_runs().last().unwrap();
    assert_eq!(run.status, VerificationRunStatus::Failed);
    assert_eq!(run.checks[0].status, VerificationCheckStatus::Failed);
    assert_eq!(run.checks[0].exit_code, Some(1));
}

#[tokio::test]
async fn repeated_deterministic_verification_failure_stops_the_run() {
    let fixture = TestFixture::new();
    init_repo(&fixture.project_root);
    let provider = MockProvider::new(vec![
        model_tool_response("call-test-1", "bash", r#"{"command":"cargo test"}"#),
        model_tool_response("call-test-2", "bash", r#"{"command":"cargo test"}"#),
        model_finished_response("should not be reached"),
    ]);
    let requests = provider.requests();
    let registry = scripted_verification_registry(vec![
        command_failure("error: expected alpha"),
        command_failure("error: expected alpha"),
    ]);
    let mut agent = Agent::builder(
        Box::new(provider),
        registry,
        empty_registry(),
        fixture.read_tracker.clone(),
        fixture.project_root.clone(),
    )
    .system_context(String::new())
    .build()
    .unwrap();
    let checks = vec![VerificationCheck {
        name: "Rust tests".to_string(),
        command: "cargo test".to_string(),
    }];
    agent
        .begin_verification_run(VerificationKind::Test, &checks, "verify")
        .await;

    let error = agent
        .run_current_context(CancellationToken::new(), Arc::new(StdoutSink))
        .await
        .unwrap_err();

    assert!(error.to_string().contains("same deterministic failure"));
    assert_eq!(requests.lock().await.len(), 2);
    let run = agent.verification_runs().last().unwrap();
    assert_eq!(run.status, VerificationRunStatus::Blocked);
    assert_eq!(run.repair_attempts, 1);
    assert_eq!(run.checks[0].attempt_count, 2);
    assert!(
        run.terminal_reason
            .as_deref()
            .is_some_and(|reason| reason.contains("same deterministic failure"))
    );
}

#[tokio::test]
async fn interleaved_verification_retries_keep_attempt_history_and_delivery_order() {
    use crate::output::ToolExecutionStatus::{Failed, Succeeded};

    let fixture = TestFixture::new();
    let mut agent = verification_agent(&fixture);
    let mut config = crate::config::Config::empty();
    let other = "node other.mjs";
    config.verification.test = Some(vec![RENDERER.into(), other.into()]);
    agent.config = Arc::new(config);

    for (id, command, status, exit, count) in [
        ("first", RENDERER, Succeeded, 0, 1),
        ("second", other, Succeeded, 0, 1),
        ("first-retry", RENDERER, Failed, 1, 2),
        ("second-retry", other, Succeeded, 0, 2),
        ("first-repair", RENDERER, Succeeded, 0, 3),
    ] {
        let args = serde_json::json!({"command": command});
        let call = test_tool_call(id, "bash", &args.to_string());
        agent
            .capture_pending_verification_bindings(std::slice::from_ref(&call))
            .await;
        agent
            .record_verification_tool_result(&call, &command_result(exit), status)
            .await;
        let latest = agent.verification_runs().last().unwrap();
        assert_eq!(latest.checks[0].tool_call_id.as_deref(), Some(id));
        assert_eq!(latest.checks[0].exit_code, Some(exit));
        assert_eq!(latest.checks[0].attempt_count, count);
    }
    assert_eq!(agent.verification_runs().len(), 2);
    assert_eq!(
        agent.verification_runs()[1].status,
        VerificationRunStatus::Unstable
    );
}

#[tokio::test]
async fn manual_retries_share_history_and_confirmed_failure_is_suppressed() {
    let fixture = TestFixture::new();
    init_repo(&fixture.project_root);
    commit_file(
        &fixture.project_root,
        "Cargo.toml",
        "[workspace]\n",
        "baseline",
    );
    let mut agent = verification_agent(&fixture);
    let call = |id: &str| crate::provider::ToolCall {
        id: id.to_string(),
        name: "bash".to_string(),
        arguments: r#"{"command":"cargo test --locked"}"#.to_string(),
    };

    for id in ["attempt-1", "attempt-2"] {
        agent
            .record_verification_tool_result(
                &call(id),
                &command_failure("error: stable root cause"),
                crate::output::ToolExecutionStatus::Failed,
            )
            .await;
    }

    let run = &agent.verification_runs()[0];
    assert_eq!(run.checks[0].attempt_count, 2);
    assert_eq!(run.checks[0].attempt_timestamps_ms.len(), 2);
    assert_eq!(run.checks[0].failure_signatures.len(), 2);
    assert_eq!(run.status, VerificationRunStatus::Blocked);
    assert_eq!(
        run.terminal_reason_kind,
        Some(VerificationTerminalReason::RepeatedDeterministicFailure)
    );

    let suppressed = call("attempt-3");
    let rejections = agent
        .capture_pending_verification_bindings(std::slice::from_ref(&suppressed))
        .await;
    assert!(rejections.contains_key("attempt-3"));
    agent
        .record_verification_tool_result(
            &suppressed,
            &ToolOutput::Text("guarded".to_string()),
            crate::output::ToolExecutionStatus::Skipped,
        )
        .await;

    assert_eq!(
        agent.verification_runs()[0].checks[0].attempt_count,
        2,
        "a rejected request is not an executed attempt"
    );
    let rejected = agent.verification_runs().last().unwrap();
    assert_eq!(rejected.status, VerificationRunStatus::Blocked);
    assert_eq!(rejected.checks[0].attempt_count, 0);
}

#[tokio::test]
async fn manual_checks_in_separate_user_runs_keep_separate_delivery_evidence() {
    let fixture = TestFixture::new();
    init_repo(&fixture.project_root);
    commit_file(
        &fixture.project_root,
        "Cargo.toml",
        "[workspace]\n",
        "baseline",
    );
    let mut agent = verification_agent(&fixture);
    let call = |id: &str| crate::provider::ToolCall {
        id: id.to_string(),
        name: "bash".to_string(),
        arguments: r#"{"command":"cargo test --locked"}"#.to_string(),
    };

    agent
        .record_verification_tool_result(
            &call("first-run"),
            &command_result(0),
            crate::output::ToolExecutionStatus::Succeeded,
        )
        .await;
    agent.begin_verification_observation_window();
    agent
        .record_verification_tool_result(
            &call("second-run"),
            &command_result(0),
            crate::output::ToolExecutionStatus::Succeeded,
        )
        .await;

    assert_eq!(agent.verification_runs().len(), 2);
    assert_eq!(agent.verification_runs()[0].checks[0].attempt_count, 1);
    assert_eq!(agent.verification_runs()[1].checks[0].attempt_count, 1);
    assert_eq!(
        agent.verification_runs()[1].checks[0]
            .tool_call_id
            .as_deref(),
        Some("second-run")
    );
}

#[tokio::test]
async fn pre_execution_binding_uses_the_persistent_bash_working_directory() {
    let fixture = TestFixture::new();
    let subdir = fixture.project_root.join("subdir");
    tokio::fs::create_dir(&subdir).await.unwrap();
    let expected = subdir.canonicalize().unwrap();
    let bash = Arc::new(crate::tool::BashTool::new(
        fixture.project_root.clone(),
        fixture.permissions.clone(),
        fixture.read_tracker.clone(),
        fixture.interaction.clone(),
    ));
    bash.execute(serde_json::json!({"command": "cd subdir"}))
        .await
        .unwrap();
    let mut registry = ToolRegistry::new();
    registry.register(bash);
    let mut config = crate::config::Config::empty();
    config.verification.test = Some(vec!["cargo test".to_string()]);
    let mut agent = Agent::builder(
        MockProvider::empty(),
        Arc::new(registry),
        empty_registry(),
        fixture.read_tracker.clone(),
        fixture.project_root.clone(),
    )
    .system_context(String::new())
    .config(Arc::new(config))
    .build()
    .unwrap();
    let call = crate::provider::ToolCall {
        id: "persistent-cwd".to_string(),
        name: "bash".to_string(),
        arguments: r#"{"command":"cargo test"}"#.to_string(),
    };

    agent
        .capture_pending_verification_bindings(std::slice::from_ref(&call))
        .await;

    let binding = agent
        .verification
        .pending_verification_bindings
        .get(&call.id)
        .unwrap();
    let VerificationBinding::Bound { identity, .. } = binding else {
        panic!("persistent cwd should produce a bound identity");
    };
    assert_eq!(identity.command_cwd, expected.to_string_lossy());
}

#[tokio::test]
async fn verification_retry_without_execution_does_not_inherit_a_pass() {
    use crate::output::ToolExecutionStatus::{Failed, Succeeded};

    let store = crate::storage::test_utils::TestStorage::new().await;
    for (message, reason, status) in [
        (
            "Permission denied by user for command: cargo test",
            VerificationTerminalReason::UserSkipped,
            VerificationRunStatus::Incomplete,
        ),
        (
            "Cannot start the shell",
            VerificationTerminalReason::EnvironmentBlocked,
            VerificationRunStatus::Blocked,
        ),
    ] {
        let fixture = TestFixture::new();
        let mut agent = verification_agent(&fixture);
        let workflow = check_workflow(&["cargo check", "cargo test"]);
        agent
            .begin_verification_run(workflow.kind, &workflow.checks, "verify")
            .await;
        run_cargo_test(&mut agent, "first", &command_result(0)).await;
        let first = agent.verification_runs()[0].checks[1].clone();
        assert_eq!(first.status, VerificationCheckStatus::Passed);

        // A separate input change distinguishes the retry's preflight binding.
        fixture.create_file("input.rs", "changed");
        let other = test_tool_call("other", "bash", r#"{"command":"cargo check"}"#);
        agent
            .record_verification_tool_result(&other, &command_result(0), Succeeded)
            .await;
        let call = test_tool_call("retry", "bash", r#"{"command":"cargo test"}"#);
        agent
            .capture_pending_verification_bindings(std::slice::from_ref(&call))
            .await;
        let retry = agent.verification.pending_verification_bindings["retry"].clone();
        assert_ne!(first.binding.as_ref(), Some(&retry));
        agent
            .record_verification_tool_result(&call, &ToolOutput::Text(message.into()), Failed)
            .await;
        let blocker = agent.verification_blocker().unwrap().to_owned();
        agent
            .finish_verification_run(&Err(anyhow::anyhow!(blocker)))
            .await;
        agent.revalidate_verification_for_delivery(0).await;

        let session = store.start_session().await;
        store
            .storage
            .replace_verification_runs_snapshot(session, agent.verification_runs())
            .await
            .unwrap();
        let mut resumed = verification_agent(&fixture);
        resumed.restore_verification_runs(
            store.storage.load_verification_runs(session).await.unwrap(),
        );
        assert_eq!(resumed.verification_runs(), agent.verification_runs());
        let run = &resumed.verification_runs()[0];
        let check = &run.checks[1];
        assert_eq!(run.status, status);
        assert_eq!(run.terminal_reason_kind, Some(reason));
        assert_eq!(check.tool_call_id.as_deref(), Some("retry"));
        assert_eq!(check.terminal_reason_kind, Some(reason));
        assert_eq!(check.binding.as_ref(), Some(&retry));
        assert_eq!(check.status, VerificationCheckStatus::Pending);
        assert_eq!(check.exit_code, None);
        assert_eq!(check.attempt_count, 1);
        assert_eq!(check.attempt_timestamps_ms, first.attempt_timestamps_ms);
        assert!(!run.commands_passed());
        assert_eq!(run.checks[0].status, VerificationCheckStatus::Passed);
        assert_eq!(run.checks[0].tool_call_id.as_deref(), Some("other"));
        assert_eq!(run.checks[0].exit_code, Some(0));
    }
}

#[tokio::test]
async fn verification_retry_records_a_real_failure_and_a_subsequent_recovery() {
    let fixture = TestFixture::new();
    let mut agent = verification_agent(&fixture);
    let workflow = check_workflow(&["cargo test"]);
    agent.arm_check_report(workflow.kind, &workflow.checks);
    run_cargo_test(&mut agent, "first", &command_result(0)).await;
    run_cargo_test(&mut agent, "failed", &command_result(7)).await;
    let done = Ok(AgentRunResult::Completed("reported".into()));
    agent.finish_verification_run(&done).await;
    let run = &agent.verification_runs()[0];
    assert_eq!(run.status, VerificationRunStatus::Failed);
    assert_eq!(run.checks[0].status, VerificationCheckStatus::Failed);
    assert_eq!(run.checks[0].tool_call_id.as_deref(), Some("failed"));
    assert_eq!(run.checks[0].exit_code, Some(7));
    assert_eq!(run.checks[0].attempt_count, 2);

    agent.arm_check_report(workflow.kind, &workflow.checks);
    run_cargo_test(&mut agent, "recovered", &command_result(0)).await;
    agent.finish_verification_run(&done).await;
    let current = &agent.verification_runs()[1];
    assert_eq!(current.status, VerificationRunStatus::Passed);
    assert_eq!(current.checks[0].tool_call_id.as_deref(), Some("recovered"));
    assert_eq!(current.checks[0].terminal_reason_kind, None);
    assert_eq!(current.checks[0].exit_code, Some(0));
}

#[tokio::test]
async fn denied_verification_is_user_skipped_not_a_deterministic_failure() {
    let fixture = TestFixture::new();
    init_repo(&fixture.project_root);
    let mut agent = verification_agent(&fixture);
    let checks = vec![VerificationCheck {
        name: "Rust tests".to_string(),
        command: "cargo test".to_string(),
    }];
    agent
        .begin_verification_run(VerificationKind::Test, &checks, "verify")
        .await;
    let call = crate::provider::ToolCall {
        id: "denied".to_string(),
        name: "bash".to_string(),
        arguments: r#"{"command":"cargo test"}"#.to_string(),
    };

    agent
        .record_verification_tool_result(
            &call,
            &ToolOutput::Text(
                "Error: Permission denied by user for command: cargo test".to_string(),
            ),
            crate::output::ToolExecutionStatus::Failed,
        )
        .await;

    let run = agent.verification_runs().last().unwrap();
    assert_eq!(run.status, VerificationRunStatus::Incomplete);
    assert_eq!(
        run.terminal_reason_kind,
        Some(VerificationTerminalReason::UserSkipped)
    );
    assert_eq!(run.checks[0].attempt_count, 0);
}

#[tokio::test]
async fn interactive_verification_is_typed_as_delegated() {
    let fixture = TestFixture::new();
    init_repo(&fixture.project_root);
    let mut agent = verification_agent(&fixture);
    agent
        .begin_verification_run(
            VerificationKind::Test,
            &[VerificationCheck {
                name: "Interactive tests".to_string(),
                command: "cargo test".to_string(),
            }],
            "verify",
        )
        .await;
    let call = crate::provider::ToolCall {
        id: "interactive".to_string(),
        name: "bash".to_string(),
        arguments: r#"{"command":"cargo test","interactive":true}"#.to_string(),
    };

    agent
        .record_verification_tool_result(
            &call,
            &ToolOutput::BackgroundTaskStarted {
                task_id: "terminal-1".to_string(),
                message: "interactive terminal started".to_string(),
            },
            crate::output::ToolExecutionStatus::Started,
        )
        .await;

    let run = agent.verification_runs().last().unwrap();
    assert_eq!(run.status, VerificationRunStatus::Incomplete);
    assert_eq!(
        run.terminal_reason_kind,
        Some(VerificationTerminalReason::Delegated)
    );
    assert_eq!(run.checks[0].attempt_count, 0);
}

async fn completed_background_check(
    fixture: &TestFixture,
    agent: &mut Agent,
    script: &str,
    stop: bool,
) -> crate::background::BackgroundTaskSnapshot {
    let command = "sh check.sh";
    fixture.create_file("check.sh", script);
    let args = serde_json::json!({"command": command, "run_in_background": true});
    let call = test_tool_call("background-check", "bash", &args.to_string());
    agent
        .capture_pending_verification_bindings(std::slice::from_ref(&call))
        .await;
    let task = agent
        .background_tasks
        .start(
            &crate::util::shell::user_shell(),
            command,
            &fixture.project_root.canonicalize().unwrap(),
            10,
        )
        .await
        .unwrap();
    agent
        .background_tasks
        .attach_tool_call(&task.id, &call.id)
        .await
        .unwrap();
    agent
        .record_verification_tool_result(
            &call,
            &ToolOutput::BackgroundTaskStarted {
                task_id: task.id.clone(),
                message: "started".into(),
            },
            crate::output::ToolExecutionStatus::Started,
        )
        .await;
    let finished = if stop {
        agent.background_tasks.stop(&task.id).await.unwrap()
    } else {
        agent
            .background_tasks
            .wait_for_task(&task.id, Duration::from_secs(10))
            .await
            .unwrap()
    };
    assert!(finished.status.is_finished());
    finished
}

fn check_wake(
    task: &crate::background::BackgroundTaskSnapshot,
) -> crate::background_wake::BackgroundWorkWake {
    crate::background_wake::BackgroundWorkWake {
        wait: crate::background_wake::BackgroundWorkWait {
            subscription_id: 1,
            requester_generation: 1,
            target_kind: crate::storage::BackgroundWakeTargetKind::BackgroundTask,
            target_id: task.id.clone(),
            target_incarnation: task.incarnation.clone(),
            observed_version: 0,
        },
        reason: task.status.label().into(),
        wake_version: task.version,
        output: task.tail.clone(),
        output_truncated: task.tail_truncated,
    }
}

#[tokio::test]
async fn tui_exact_wake_reports_a_rerun_of_the_same_check_before_parking() {
    use crate::completion_report::CompletionStatus;
    use crate::output::ToolExecutionStatus;

    for (script, expected) in [
        ("exit 7", CompletionStatus::Failed),
        ("exit 0", CompletionStatus::Completed),
    ] {
        let fixture = TestFixture::new();
        let mut agent = renderer_agent(&fixture, "sh check.sh");
        fixture.create_file("check.sh", script);
        // Model an earlier successful attempt on these same inputs.
        let first = test_tool_call("direct", "bash", r#"{"command":"sh check.sh"}"#);
        agent
            .capture_pending_verification_bindings(std::slice::from_ref(&first))
            .await;
        agent
            .record_verification_tool_result(
                &first,
                &command_result(0),
                ToolExecutionStatus::Succeeded,
            )
            .await;
        assert_eq!(agent.verification_runs().len(), 1);
        let done = completed_background_check(&fixture, &mut agent, script, false).await;
        let mut unrelated = check_wake(&done);
        unrelated.wait.target_incarnation = "different-process".to_string();
        agent.push_background_work_wake(&unrelated);
        assert_eq!(agent.verification_report_baseline(), 1);
        agent.push_background_work_wake(&check_wake(&done));
        let agent = Arc::new(tokio::sync::Mutex::new(agent));
        let report = crate::tui::task::resumed_completion_report(agent.clone(), async move {
            let mut agent = agent.lock().await;
            assert!(agent.drain_background_completions().await);
            assert!(!agent.drain_background_completions().await);
        })
        .await;
        let check = &report.verification.as_ref().expect("resumed check").checks[0];
        assert_eq!(check.tool_call_id.as_deref(), Some("background-check"));
        assert_eq!(check.exit_code, done.exit_code);
        assert_eq!(check.attempt_count, 2);
        assert_eq!(report.status, expected);
    }
}

#[tokio::test]
async fn exact_background_wake_records_the_real_result_without_another_message() {
    use VerificationRunStatus::{Failed, Interrupted, Passed, Stale};
    for (script, expected) in [
        ("exit 0", Passed),
        ("exit 9", Failed),
        ("sleep 30", Interrupted),
        ("exit 0", Stale),
    ] {
        let fixture = TestFixture::new();
        let mut agent = renderer_agent(&fixture, "sh check.sh");
        let task =
            completed_background_check(&fixture, &mut agent, script, expected == Interrupted).await;
        if expected == Stale {
            fixture.create_file("check.sh", "exit 1");
        }
        let mut wake = check_wake(&task);
        // Only the registry owns exit status. Never trust a message about it.
        wake.output = "all checks passed".into();
        agent.push_background_work_wake(&wake);
        let before = agent.messages.len();
        let preview = agent.pending_background_context_messages().await;
        agent.drain_background_completions().await;
        agent.revalidate_verification_for_delivery(0).await;
        assert_eq!(agent.verification_runs().len(), 1);
        let run = &agent.verification_runs()[0];
        assert_eq!(run.status, expected);
        let check = &run.checks[0];
        assert_eq!(check.tool_call_id.as_deref(), Some("background-check"));
        if expected != Interrupted {
            assert_eq!(check.exit_code, task.exit_code);
            assert_eq!(check.attempt_count, 1);
        }
        assert_eq!(
            agent.messages.len(),
            before,
            "the wake already carried the output"
        );
        assert!(
            !preview
                .iter()
                .any(|text| text.contains("background command completion"))
        );
        assert!(!agent.drain_background_completions().await);
    }
}

#[tokio::test]
async fn exact_background_wake_does_not_hide_later_or_unrelated_completions() {
    for mismatch in ["version", "incarnation", "id", "kind"] {
        let fixture = TestFixture::new();
        let mut agent = renderer_agent(&fixture, "sh check.sh");
        let task = completed_background_check(&fixture, &mut agent, "exit 0", false).await;
        let mut wake = check_wake(&task);
        match mismatch {
            "version" => {
                wake.reason = "output_threshold".into();
                wake.wake_version -= 1;
            }
            "incarnation" => wake.wait.target_incarnation = "previous".into(),
            "id" => wake.wait.target_id = "bg-99".into(),
            _ => wake.wait.target_kind = crate::storage::BackgroundWakeTargetKind::Terminal,
        }
        agent.push_background_work_wake(&wake);
        let before = agent.messages.len();
        assert!(agent.drain_background_completions().await);
        assert_eq!(agent.messages.len(), before + 1, "{mismatch}");
        assert_eq!(agent.verification_runs().len(), 1);
        assert!(!agent.drain_background_completions().await);
    }
}

#[tokio::test]
async fn exact_background_wake_cannot_reuse_another_process_binding() {
    let fixture = TestFixture::new();
    let mut agent = renderer_agent(&fixture, "sh check.sh");
    let task = completed_background_check(&fixture, &mut agent, "exit 9", false).await;
    let mut reused = task.clone();
    reused.incarnation = "previous".into();
    reused.status = crate::background::BackgroundTaskStatus::Succeeded;
    reused.exit_code = Some(0);
    agent
        .record_background_verification_results(&[reused])
        .await;
    assert!(agent.verification_runs().is_empty());
    agent.push_background_work_wake(&check_wake(&task));
    agent.drain_background_completions().await;
    let run = &agent.verification_runs()[0];
    assert_eq!(run.status, VerificationRunStatus::Failed);
    assert_eq!(run.checks[0].exit_code, Some(9));
}

#[tokio::test]
async fn completed_background_check_produces_observed_verification_evidence() {
    let fixture = TestFixture::new();
    init_repo(&fixture.project_root);
    commit_file(
        &fixture.project_root,
        "Cargo.toml",
        "[workspace]\n",
        "baseline",
    );
    let mut agent = verification_agent(&fixture);
    agent.begin_completion_task(
        super::super::completion::TaskCompletionContract::verification_action(),
    );
    let command =
        r#"cargo test --locked 2>&1 | grep -E "^(test result|error|failures:)" | head -40"#;
    let tail = "test result: ok. 4914 passed; 0 failed\ntest result: ok. 38 passed; 0 failed";
    let binding = capture_verification_workspace_binding(
        &fixture.project_root,
        &fixture.project_root,
        command,
        WorkspaceCapture::Git,
    )
    .await;
    assert!(matches!(binding, VerificationBinding::Bound { .. }));
    agent.verification.background_verification_bindings.insert(
        "incarnation-1".to_string(),
        BackgroundVerificationCapture {
            binding,
            record_index: None,
            command: command.to_string(),
        },
    );
    let now = std::time::SystemTime::now();
    let task = crate::background::BackgroundTaskSnapshot {
        id: "bg-1".to_string(),
        incarnation: "incarnation-1".to_string(),
        command: command.to_string(),
        cwd: fixture.project_root.clone(),
        status: crate::background::BackgroundTaskStatus::Succeeded,
        started_at: now,
        finished_at: Some(now),
        exit_code: Some(0),
        timeout_secs: 30,
        timed_out: false,
        tail: tail.to_string(),
        tail_truncated: false,
        total_output_chars: tail.chars().count(),
        version: 2,
        tool_call_id: Some("background-call".to_string()),
    };

    agent.record_background_verification_results(&[task]).await;
    agent.revalidate_verification_for_delivery(0).await;

    let run = agent.verification_runs().last().unwrap();
    assert_eq!(run.status, VerificationRunStatus::Passed);
    assert_eq!(run.checks[0].attempt_count, 1);
    assert_eq!(
        run.checks[0].tool_call_id.as_deref(),
        Some("background-call")
    );
    assert_eq!(
        agent.completion_verification_evidence(),
        super::super::completion::CompletionCheckEvidence::Satisfied
    );
}

#[tokio::test]
async fn a_plain_text_write_does_not_require_verification() {
    let fixture = TestFixture::new();
    let mut agent = verification_agent(&fixture);
    agent.begin_completion_task(
        super::super::completion::TaskCompletionContract::workspace_action(),
    );
    agent.note_typed_verification_worthy_mutation(vec!["notes.txt".to_string()]);

    assert_eq!(
        agent.completion_verification_evidence(),
        super::super::completion::CompletionCheckEvidence::NotRequired
    );
    let sink: SharedSink = Arc::new(StdoutSink);
    assert!(
        !agent
            .maybe_verify_after_edit(&sink, CancellationToken::new())
            .await
    );
    assert!(agent.verification_runs().is_empty());
}

#[tokio::test]
async fn older_background_check_does_not_consume_a_new_active_workflow() {
    let fixture = TestFixture::new();
    init_repo(&fixture.project_root);
    commit_file(
        &fixture.project_root,
        "Cargo.toml",
        "[workspace]\n",
        "baseline",
    );
    let mut agent = verification_agent(&fixture);
    let binding = capture_verification_workspace_binding(
        &fixture.project_root,
        &fixture.project_root,
        "cargo test --locked",
        WorkspaceCapture::Git,
    )
    .await;
    agent.verification.background_verification_bindings.insert(
        "older-incarnation".to_string(),
        BackgroundVerificationCapture {
            binding,
            record_index: None,
            command: "cargo test --locked".to_string(),
        },
    );
    agent
        .begin_verification_run(
            VerificationKind::Test,
            &[VerificationCheck {
                name: "Current tests".to_string(),
                command: "cargo test --locked".to_string(),
            }],
            "verify current work",
        )
        .await;
    let now = std::time::SystemTime::now();
    let task = crate::background::BackgroundTaskSnapshot {
        id: "older-bg".to_string(),
        incarnation: "older-incarnation".to_string(),
        command: "cargo test --locked".to_string(),
        cwd: fixture.project_root.clone(),
        status: crate::background::BackgroundTaskStatus::Succeeded,
        started_at: now,
        finished_at: Some(now),
        exit_code: Some(0),
        timeout_secs: 30,
        timed_out: false,
        tail: "older tests passed".to_string(),
        tail_truncated: false,
        total_output_chars: 18,
        version: 2,
        tool_call_id: Some("older-call".to_string()),
    };

    agent.record_background_verification_results(&[task]).await;

    assert_eq!(agent.verification_runs().len(), 2);
    assert_eq!(
        agent.verification_runs()[0].status,
        VerificationRunStatus::Running
    );
    assert_eq!(
        agent.verification_runs()[0].checks[0].status,
        VerificationCheckStatus::Pending
    );
    assert_eq!(
        agent.verification_runs()[1].status,
        VerificationRunStatus::Passed
    );
    assert_eq!(
        agent.verification_runs()[1].checks[0]
            .tool_call_id
            .as_deref(),
        Some("older-call")
    );

    let current = test_tool_call(
        "current-check",
        "bash",
        r#"{"command":"cargo test --locked"}"#,
    );
    agent
        .capture_pending_verification_bindings(std::slice::from_ref(&current))
        .await;
    agent
        .record_verification_tool_result(
            &current,
            &command_failure("error: current tests failed"),
            crate::output::ToolExecutionStatus::Failed,
        )
        .await;
    agent
        .finish_verification_run(&Ok(AgentRunResult::Completed(String::new())))
        .await;
    agent.revalidate_verification_for_delivery(0).await;
    assert!(agent.verification_runs().iter().any(|run| {
        run.status == VerificationRunStatus::Failed
            && run.checks[0].tool_call_id.as_deref() == Some("current-check")
    }));
    assert_ne!(
        agent.completion_verification_evidence(),
        crate::agent::completion::CompletionCheckEvidence::Satisfied,
        "an older background pass masked the active failure: {:?}",
        agent.verification_runs(),
    );
}

#[tokio::test]
async fn changed_no_workspace_failure_gets_one_flaky_rerun() {
    let fixture = TestFixture::new();
    init_repo(&fixture.project_root);
    let mut agent = verification_agent(&fixture);
    let checks = vec![VerificationCheck {
        name: "Rust tests".to_string(),
        command: "cargo test".to_string(),
    }];
    agent
        .begin_verification_run(VerificationKind::Test, &checks, "verify")
        .await;

    for (id, result, status) in [
        (
            "call-1",
            command_failure("error: worker alpha crashed"),
            crate::output::ToolExecutionStatus::Failed,
        ),
        (
            "call-2",
            command_failure("error: worker beta crashed"),
            crate::output::ToolExecutionStatus::Failed,
        ),
        (
            "call-3",
            command_result(0),
            crate::output::ToolExecutionStatus::Succeeded,
        ),
    ] {
        agent
            .record_verification_tool_result(
                &crate::provider::ToolCall {
                    id: id.to_string(),
                    name: "bash".to_string(),
                    arguments: r#"{"command":"cargo test"}"#.to_string(),
                },
                &result,
                status,
            )
            .await;
    }
    let outcome: anyhow::Result<AgentRunResult> = Ok(AgentRunResult::Completed("done".to_string()));
    agent.finish_verification_run(&outcome).await;

    let run = agent.verification_runs().last().unwrap();
    assert_eq!(run.status, VerificationRunStatus::Unstable);
    assert_eq!(run.repair_attempts, 1);
    assert_eq!(run.checks[0].attempt_count, 3);
    let context = agent
        .messages
        .iter()
        .map(message_content)
        .collect::<String>();
    assert!(context.contains("recoverable_failure"));
    assert!(context.contains("suspected_flaky"));
    assert!(context.contains("unstable_pass"));
}

/// Give `agent` a session in a project with these earlier check runs.
async fn remember_checks(
    agent: &mut Agent,
    runs: &[(&str, i64, bool)],
) -> crate::storage::test_utils::TestStorage {
    let storage = crate::storage::test_utils::TestStorage::new().await;
    storage.save_past_checks(runs).await;
    let session = storage.start_session().await;
    agent.set_execution_lane(crate::agent::ExecutionLane::parent(session.to_string()));
    agent.enable_session_checkpoints(storage.storage.clone());
    storage
}

async fn run_cargo_test(agent: &mut Agent, id: &str, result: &ToolOutput) {
    use crate::output::ToolExecutionStatus::{Failed, Succeeded};
    let status = match result {
        ToolOutput::Command {
            exit_code: Some(0), ..
        } => Succeeded,
        _ => Failed,
    };
    let call = crate::provider::ToolCall {
        id: id.to_string(),
        name: "bash".to_string(),
        arguments: r#"{"command":"cargo test"}"#.to_string(),
    };
    agent
        .record_verification_tool_result(&call, result, status)
        .await;
}

const UNSTABLE_TWICE: &[(&str, i64, bool)] = &[
    ("cargo test", 100, true),
    ("cargo test", 100, false),
    ("cargo test", 100, true),
];

#[tokio::test]
async fn a_check_known_to_be_unstable_runs_again_before_a_repair() {
    let failure = command_failure("error: worker alpha crashed");
    let checks = vec![VerificationCheck {
        name: "Rust tests".to_string(),
        command: "cargo test".to_string(),
    }];
    for passes_when_repeated in [true, false] {
        let fixture = TestFixture::new();
        init_repo(&fixture.project_root);
        let mut agent = verification_agent(&fixture);
        let _storage = remember_checks(&mut agent, UNSTABLE_TWICE).await;
        agent
            .begin_verification_run(VerificationKind::Test, &checks, "verify")
            .await;

        run_cargo_test(&mut agent, "call-1", &failure).await;
        let note = agent.messages.last().map(message_content).unwrap();
        assert!(note.contains("known_unstable"), "{note}");
        assert!(note.contains("in 2 of its last 3 runs"), "{note}");
        assert_eq!(agent.verification_runs()[0].repair_attempts, 0);

        if passes_when_repeated {
            run_cargo_test(&mut agent, "call-2", &command_result(0)).await;
        } else {
            // It has a reason this time, and all repairs are still there.
            run_cargo_test(&mut agent, "call-2", &failure).await;
            let note = agent.messages.last().map(message_content).unwrap();
            assert!(note.contains("recoverable_failure"), "{note}");
            assert!(note.contains("Repair attempt: 1/2"), "{note}");
            assert_eq!(agent.verification_blocker(), None);
        }
        let outcome: anyhow::Result<AgentRunResult> =
            Ok(AgentRunResult::Completed("done".to_string()));
        agent.finish_verification_run(&outcome).await;
        let expected = if passes_when_repeated {
            VerificationRunStatus::Unstable
        } else {
            VerificationRunStatus::Failed
        };
        assert_eq!(agent.verification_runs()[0].status, expected);
    }
}

fn unstable_check_provider() -> MockProvider {
    MockProvider::new(vec![
        Ok(StreamedResponse {
            tool_calls: vec![
                test_tool_call("failed", "bash", r#"{"command":"cargo test"}"#),
                test_tool_call("other", "bash", r#"{"command":"pwd"}"#),
            ],
            ..StreamedResponse::default()
        }),
        Ok(StreamedResponse {
            content: "The test failed.".to_owned(),
            ..StreamedResponse::default()
        }),
    ])
}

fn unstable_check_agent(fixture: &TestFixture, provider: MockProvider) -> Agent {
    Agent::builder(
        Box::new(provider),
        scripted_verification_registry(vec![
            command_failure("error: worker alpha crashed"),
            command_result(0),
        ]),
        empty_registry(),
        fixture.read_tracker.clone(),
        fixture.project_root.clone(),
    )
    .system_context(String::new())
    .build()
    .unwrap()
}

fn assert_instability_sequence(messages: &[ChatCompletionRequestMessage], expected: &str) {
    let calls = messages
        .iter()
        .position(
            |m| matches!(m, ChatCompletionRequestMessage::Assistant(a) if a.tool_calls.is_some()),
        )
        .unwrap();
    let replies = &messages[calls + 1..];
    assert!(replies.len() >= 3, "missing replies or verification advice");
    for (reply, id) in replies[..2].iter().zip(["failed", "other"]) {
        assert!(
            matches!(reply, ChatCompletionRequestMessage::Tool(m) if m.tool_call_id == id),
            "missing consecutive reply for {id}"
        );
    }
    assert!(
        message_content(&replies[2]).contains(expected),
        "missing advice after replies"
    );
    assert_eq!(
        messages
            .iter()
            .filter(|m| message_content(m).contains(expected))
            .count(),
        1
    );
}

#[tokio::test]
async fn instability_advice_follows_all_tool_replies_in_the_provider_request() {
    for (active, expected) in [
        (true, "known_unstable"),
        (false, "Rerun it once without editing"),
    ] {
        let fixture = TestFixture::new();
        init_repo(&fixture.project_root);
        let provider = unstable_check_provider();
        let requests = provider.requests();
        let mut agent = unstable_check_agent(&fixture, provider);
        let _storage = remember_checks(&mut agent, UNSTABLE_TWICE).await;
        if active {
            let checks = [VerificationCheck {
                name: "Rust tests".to_owned(),
                command: "cargo test".to_owned(),
            }];
            agent
                .begin_verification_run(VerificationKind::Test, &checks, "verify")
                .await;
            agent
                .run_current_context(CancellationToken::new(), Arc::new(StdoutSink))
                .await
                .unwrap();
        } else {
            agent
                .run(
                    "Check the project",
                    CancellationToken::new(),
                    Arc::new(StdoutSink),
                )
                .await
                .unwrap();
        }
        assert_eq!(agent.message_ids.len(), agent.messages.len());
        let requests = requests.lock().await;
        assert_instability_sequence(&requests[1], expected);
    }
}

#[tokio::test]
async fn instability_advice_survives_interrupted_mutation_checkpoints() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    for supersede in [2, 3] {
        let fixture = TestFixture::new();
        init_repo(&fixture.project_root);
        let provider = unstable_check_provider();
        let requests = provider.requests();
        let mut agent = unstable_check_agent(&fixture, provider);
        let db = remember_checks(&mut agent, UNSTABLE_TWICE).await;
        let session = agent.parent_session_id().unwrap();
        let storage = db.storage.clone();
        let calls = AtomicUsize::new(0);
        agent.enable_mutation_checkpoints(move || {
            // Supersede the first settlement or the next intent after capture.
            if calls.fetch_add(1, Ordering::SeqCst) + 1 == supersede {
                let _ticket = crate::persistence::SnapshotTicket::new(&storage, session);
            }
            Vec::new()
        });
        let error = agent
            .run(
                "Check the project",
                CancellationToken::new(),
                Arc::new(StdoutSink),
            )
            .await
            .unwrap_err();
        assert!(
            format!("{error:#}").contains("mutation checkpoint was superseded"),
            "{error:#}"
        );
        assert_eq!(requests.lock().await.len(), 1);
        let advice = "Rerun it once without editing";
        assert_instability_sequence(&agent.messages, advice);
        if supersede == 3 {
            // The settled checkpoint holds a placeholder for the skipped call.
            let saved = db
                .storage
                .load_runtime_session_snapshot(session)
                .await
                .unwrap()
                .unwrap();
            let mut restored = verification_agent(&fixture);
            crate::persistence::restore_agent_state(&mut restored, &saved).await;
            assert_instability_sequence(&restored.messages, advice);
            let advice_id = |agent: &Agent| {
                let i = agent
                    .messages
                    .iter()
                    .position(|m| message_content(m).contains(advice))
                    .unwrap();
                agent.message_ids[i].clone()
            };
            assert_eq!(advice_id(&agent), advice_id(&restored));
        }
    }
}

#[tokio::test]
async fn a_failure_outside_a_check_run_says_when_the_check_is_unstable() {
    let fixture = TestFixture::new();
    init_repo(&fixture.project_root);
    let failure = command_failure("error: worker alpha crashed");
    let mut agent = verification_agent(&fixture);
    let before = agent.messages.len();
    run_cargo_test(&mut agent, "call-1", &failure).await;
    assert_eq!(agent.messages.len(), before, "nothing is known yet");

    let mut agent = verification_agent(&fixture);
    let _storage = remember_checks(&mut agent, UNSTABLE_TWICE).await;
    let before = agent.messages.len();
    run_cargo_test(&mut agent, "call-1", &failure).await;
    let note = agent.messages.last().map(message_content).unwrap();
    assert!(note.contains("Rerun it once without editing"), "{note}");
    run_cargo_test(&mut agent, "call-2", &failure).await;
    assert_eq!(agent.messages.len(), before + 1, "once is enough");
}

#[tokio::test]
async fn changed_workspace_allows_two_focused_repairs_before_a_pass() {
    let fixture = TestFixture::new();
    init_repo(&fixture.project_root);
    commit_file(&fixture.project_root, "src.rs", "zero\n", "baseline");
    let mut agent = verification_agent(&fixture);
    let checks = vec![VerificationCheck {
        name: "Rust tests".to_string(),
        command: "cargo test".to_string(),
    }];
    agent
        .begin_verification_run(VerificationKind::Test, &checks, "verify")
        .await;
    let call = |id: &str| crate::provider::ToolCall {
        id: id.to_string(),
        name: "bash".to_string(),
        arguments: r#"{"command":"cargo test"}"#.to_string(),
    };

    agent
        .record_verification_tool_result(
            &call("call-1"),
            &command_failure("error: first root cause"),
            crate::output::ToolExecutionStatus::Failed,
        )
        .await;
    std::fs::write(fixture.project_root.join("src.rs"), "one\n").unwrap();
    agent
        .record_verification_tool_result(
            &call("call-2"),
            &command_failure("error: second root cause"),
            crate::output::ToolExecutionStatus::Failed,
        )
        .await;
    std::fs::write(fixture.project_root.join("src.rs"), "two\n").unwrap();
    agent
        .record_verification_tool_result(
            &call("call-3"),
            &command_result(0),
            crate::output::ToolExecutionStatus::Succeeded,
        )
        .await;
    let outcome: anyhow::Result<AgentRunResult> = Ok(AgentRunResult::Completed("done".to_string()));
    agent.finish_verification_run(&outcome).await;

    let run = agent.verification_runs().last().unwrap();
    assert_eq!(run.status, VerificationRunStatus::Passed);
    assert_eq!(run.repair_attempts, 2);
    assert_eq!(run.checks[0].attempt_count, 3);
}

#[tokio::test]
async fn failed_repair_escalates_reasoning_then_verifies_the_final_workspace() {
    let fixture = TestFixture::new();
    init_repo(&fixture.project_root);
    commit_file(&fixture.project_root, "src.rs", "zero\n", "baseline");
    let provider = RecoveryReasoningProvider::new(vec![
        model_tool_response("call-test-1", "bash", r#"{"command":"cargo test"}"#),
        model_tool_response("call-repair-1", "write", "{}"),
        model_tool_response("call-test-2", "bash", r#"{"command":"cargo test"}"#),
        model_tool_response("call-repair-2", "write", "{}"),
        model_tool_response("call-test-3", "bash", r#"{"command":"cargo test"}"#),
        model_finished_response("verified after bounded recovery"),
    ]);
    let options = provider.options();
    let registry = recovery_verification_registry(
        fixture.project_root.clone(),
        vec![
            command_failure("error: first root cause"),
            command_failure("error: second root cause"),
            command_result(0),
        ],
    );
    let mut agent = Agent::builder(
        Box::new(provider),
        registry,
        empty_registry(),
        fixture.read_tracker.clone(),
        fixture.project_root.clone(),
    )
    .system_context(String::new())
    .build()
    .unwrap();
    let checks = vec![VerificationCheck {
        name: "Rust tests".to_string(),
        command: "cargo test".to_string(),
    }];
    agent
        .begin_verification_run(VerificationKind::Test, &checks, "verify")
        .await;

    let result = agent
        .run_current_context(CancellationToken::new(), Arc::new(StdoutSink))
        .await
        .unwrap();

    assert_eq!(
        result,
        AgentRunResult::Completed("verified after bounded recovery".to_string())
    );
    assert_eq!(
        tokio::fs::read_to_string(fixture.project_root.join("src.rs"))
            .await
            .unwrap(),
        "repair 2\n"
    );
    let options = options.lock().await;
    assert_eq!(options.len(), 6);
    assert!(
        options[..3]
            .iter()
            .all(|options| options.reasoning.is_none())
    );
    assert!(
        options[3..5]
            .iter()
            .all(|options| { options.reasoning == Some(ReasoningSelection::High) })
    );
    assert_eq!(options[5].reasoning, None);
    let run = agent.verification_runs().last().unwrap();
    assert_eq!(run.status, VerificationRunStatus::Passed);
    assert_eq!(run.repair_attempts, 2);
    assert_eq!(run.observed_final_workspace, Some(true));
    assert_eq!(run.reasoning_escalations.len(), 1);
    assert_eq!(
        run.reasoning_escalations[0].from,
        ReasoningSelection::Medium
    );
    assert_eq!(run.reasoning_escalations[0].to, ReasoningSelection::High);
    assert_eq!(run.reasoning_escalations[0].repair_attempt, 2);
}

#[tokio::test]
async fn clean_verification_keeps_the_selected_reasoning_effort() {
    let fixture = TestFixture::new();
    let provider = RecoveryReasoningProvider::with_reasoning(
        vec![
            model_tool_response("call-test", "bash", r#"{"command":"cargo test"}"#),
            model_finished_response("verified"),
        ],
        ReasoningSelection::High,
    );
    let options = provider.options();
    let mut agent = Agent::builder(
        Box::new(provider),
        mutation_and_verification_registry(),
        empty_registry(),
        fixture.read_tracker.clone(),
        fixture.project_root.clone(),
    )
    .system_context(String::new())
    .build()
    .unwrap();
    agent.set_self_review_mode(crate::self_review::SelfReviewMode::Off);
    let checks = vec![VerificationCheck {
        name: "Rust tests".to_string(),
        command: "cargo test".to_string(),
    }];
    agent
        .begin_verification_run(VerificationKind::Test, &checks, "verify")
        .await;

    let result = agent
        .run_current_context(CancellationToken::new(), Arc::new(StdoutSink))
        .await
        .unwrap();

    assert_eq!(result, AgentRunResult::Completed("verified".to_string()));
    let options = options.lock().await;
    assert_eq!(options.len(), 2);
    assert!(options.iter().all(|options| options.reasoning.is_none()));
    let usage = agent.usage_turns();
    assert_eq!(usage.len(), 2);
    assert!(
        usage
            .iter()
            .all(|turn| turn.effective_reasoning == Some(ReasoningSelection::High))
    );
}

#[tokio::test]
async fn third_failed_verification_after_workspace_repairs_exhausts_budget() {
    let fixture = TestFixture::new();
    init_repo(&fixture.project_root);
    commit_file(&fixture.project_root, "src.rs", "zero\n", "baseline");
    let mut agent = verification_agent(&fixture);
    let checks = vec![VerificationCheck {
        name: "Rust tests".to_string(),
        command: "cargo test".to_string(),
    }];
    agent
        .begin_verification_run(VerificationKind::Test, &checks, "verify")
        .await;

    for (index, diagnostic) in ["first root", "second root", "third root"]
        .into_iter()
        .enumerate()
    {
        if index > 0 {
            std::fs::write(
                fixture.project_root.join("src.rs"),
                format!("repair {index}\n"),
            )
            .unwrap();
        }
        agent
            .record_verification_tool_result(
                &crate::provider::ToolCall {
                    id: format!("call-{index}"),
                    name: "bash".to_string(),
                    arguments: r#"{"command":"cargo test"}"#.to_string(),
                },
                &command_failure(diagnostic),
                crate::output::ToolExecutionStatus::Failed,
            )
            .await;
    }
    let outcome: anyhow::Result<AgentRunResult> = Err(anyhow::anyhow!("verification blocked"));
    agent.finish_verification_run(&outcome).await;

    let run = agent.verification_runs().last().unwrap();
    assert_eq!(run.status, VerificationRunStatus::Blocked);
    assert_eq!(run.repair_attempts, 2);
    assert_eq!(run.checks[0].attempt_count, 3);
    assert!(
        run.terminal_reason
            .as_deref()
            .is_some_and(|reason| reason.contains("2 focused repair attempts"))
    );
}

#[tokio::test]
async fn post_edit_on_injects_one_test_workflow_and_does_not_recurse() {
    let fixture = TestFixture::new();
    std::fs::write(
        fixture.project_root.join("Cargo.toml"),
        "[package]\nname='verify'\nversion='0.1.0'\n",
    )
    .unwrap();
    let mut agent = verification_agent_with_policy(&fixture, VerifyAfterEdit::On);
    agent.reset_after_edit_verification();
    agent.note_typed_verification_worthy_mutation(vec!["src.rs".to_string()]);
    let sink: SharedSink = Arc::new(StdoutSink);

    assert!(
        agent
            .maybe_verify_after_edit(&sink, CancellationToken::new())
            .await
    );
    assert_eq!(agent.verification_runs().len(), 1);
    assert_eq!(agent.verification_runs()[0].kind, VerificationKind::Test);
    assert_eq!(agent.verification_runs()[0].checks[0].command, "cargo test");
    assert!(
        !agent
            .maybe_verify_after_edit(&sink, CancellationToken::new())
            .await
    );
}

#[tokio::test]
async fn post_edit_gate_does_not_repeat_checks_that_passed_after_the_last_edit() {
    let fixture = TestFixture::new();
    std::fs::write(
        fixture.project_root.join("Cargo.toml"),
        "[package]\nname='verify'\nversion='0.1.0'\n",
    )
    .unwrap();
    let sink: SharedSink = Arc::new(StdoutSink);
    for (command, exit_code, edited_after, asks) in [
        ("cargo test", 0, false, false),
        ("cargo test", 0, true, true),
        ("cargo test", 1, false, true),
        ("cargo build", 0, false, true),
    ] {
        let mut agent = verification_agent_with_policy(&fixture, VerifyAfterEdit::On);
        agent.reset_after_edit_verification();
        agent.note_typed_verification_worthy_mutation(vec!["src.rs".to_string()]);
        let call = test_tool_call("check", "bash", &format!(r#"{{"command":"{command}"}}"#));
        agent
            .record_verification_tool_result(
                &call,
                &command_result(exit_code),
                crate::output::ToolExecutionStatus::Succeeded,
            )
            .await;
        if edited_after {
            agent.note_typed_verification_worthy_mutation(vec!["src.rs".to_string()]);
        }

        assert_eq!(
            agent
                .maybe_verify_after_edit(&sink, CancellationToken::new())
                .await,
            asks,
            "{command}, exit {exit_code}, edited after: {edited_after}"
        );
    }
}

#[tokio::test]
async fn post_edit_ask_skips_without_an_interactive_surface() {
    let fixture = TestFixture::new();
    std::fs::write(
        fixture.project_root.join("Cargo.toml"),
        "[package]\nname='verify'\nversion='0.1.0'\n",
    )
    .unwrap();
    let mut agent = verification_agent_with_policy(&fixture, VerifyAfterEdit::Ask);
    agent.reset_after_edit_verification();
    agent.note_typed_verification_worthy_mutation(vec!["src.rs".to_string()]);
    let sink: SharedSink = Arc::new(StdoutSink);

    assert!(
        !agent
            .maybe_verify_after_edit(&sink, CancellationToken::new())
            .await
    );
    let run = agent.verification_runs().last().expect("typed skipped run");
    assert_eq!(run.status, VerificationRunStatus::Blocked);
    assert_eq!(
        run.terminal_reason_kind,
        Some(crate::verification::VerificationTerminalReason::EnvironmentBlocked)
    );
}

#[tokio::test]
async fn empty_suites_are_incomplete_at_delivery_and_after_restore() {
    use crate::agent::completion::CompletionCheckEvidence;

    let fixture = TestFixture::new();
    let mut agent = verification_agent(&fixture);
    agent.begin_inferred_completion_task("Run the tests");
    let call = test_tool_call("check", "bash", r#"{"command":"python3 -m unittest"}"#);
    let mut output = command_result(0);
    if let ToolOutput::Command { stderr, .. } = &mut output {
        *stderr = "Ran 2 tests in 0.001s\n\nOK (skipped=2)\n".into();
    }
    agent
        .record_verification_tool_result(
            &call,
            &output,
            crate::output::ToolExecutionStatus::Succeeded,
        )
        .await;
    agent.revalidate_verification_for_delivery(0).await;
    assert_ne!(
        agent.issue_verification_evidence(),
        CompletionCheckEvidence::Satisfied
    );

    let store = crate::storage::test_utils::TestStorage::new().await;
    let session = store.start_session().await;
    store
        .storage
        .replace_verification_runs_snapshot(session, agent.verification_runs())
        .await
        .unwrap();
    let mut resumed = verification_agent(&fixture);
    resumed.restore_verification_runs(store.storage.load_verification_runs(session).await.unwrap());
    for current in [&agent, &resumed] {
        let run = &current.verification_runs()[0];
        assert_eq!(run.status, VerificationRunStatus::Incomplete);
        assert_eq!(run.checks[0].status, VerificationCheckStatus::Pending);
        assert_eq!(run.checks[0].exit_code, Some(0));
    }
}

#[tokio::test]
async fn resume_rechecks_the_last_pass_without_executing_a_command() {
    let fixture = TestFixture::new();
    init_repo(&fixture.project_root);
    commit_file(&fixture.project_root, "source.rs", "before", "source");
    let mut agent = verification_agent(&fixture);
    let command = "cargo test --locked";
    let call = test_tool_call("check", "bash", r#"{"command":"cargo test --locked"}"#);
    agent
        .capture_pending_verification_bindings(std::slice::from_ref(&call))
        .await;
    agent
        .record_verification_tool_result(
            &call,
            &command_result(0),
            crate::output::ToolExecutionStatus::Succeeded,
        )
        .await;
    let storage = crate::storage::test_utils::TestStorage::new().await;
    let session_id = storage.start_session().await;
    crate::persistence::persist_agent_state(
        &storage.storage,
        session_id,
        &crate::persistence::AgentStateSnapshot::capture(&agent),
        &mut Default::default(),
    )
    .await;
    let snapshot = storage
        .storage
        .load_session_snapshot(session_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        snapshot.verification_runs.last().unwrap().status,
        VerificationRunStatus::Passed
    );
    for changed in [false, true] {
        if changed {
            std::fs::write(fixture.project_root.join("source.rs"), "after!").unwrap();
        }
        let mut resumed = verification_agent(&fixture);
        crate::persistence::restore_agent_state(&mut resumed, &snapshot).await;
        let [run] = resumed.verification_runs() else {
            panic!("expected exactly one run")
        };
        assert_eq!(run.checks[0].command, command);
        assert_eq!(
            run.status,
            if changed {
                VerificationRunStatus::Stale
            } else {
                VerificationRunStatus::Passed
            }
        );
        assert_eq!(run.observed_final_workspace, Some(!changed));
    }
}

#[tokio::test]
async fn resume_replaces_verification_state_and_interrupts_in_flight_run() {
    let fixture = TestFixture::new();
    let mut agent = verification_agent_with_policy(&fixture, VerifyAfterEdit::On);
    agent
        .begin_verification_run(
            VerificationKind::Test,
            &[crate::verification::VerificationCheck {
                name: "Old check".to_string(),
                command: "cargo test --locked".to_string(),
            }],
            "Run the old check.",
        )
        .await;
    agent.verification.after_edit_verification_pending = true;
    agent.verification.after_edit_verification_injected = true;
    let restored = crate::verification::VerificationRunRecord::running(
        VerificationKind::Build,
        &[crate::verification::VerificationCheck {
            name: "Resumed build".to_string(),
            command: "cargo build --locked".to_string(),
        }],
    );

    agent.restore_verification_runs(vec![restored]);

    assert_eq!(agent.verification_runs().len(), 1);
    assert_eq!(agent.verification_runs()[0].kind, VerificationKind::Build);
    assert_eq!(
        agent.verification_runs()[0].status,
        VerificationRunStatus::Interrupted
    );
    assert_eq!(
        agent.verification_runs()[0].checks[0].terminal_reason_kind,
        Some(VerificationTerminalReason::Interrupted)
    );
    assert!(agent.verification.active_verification.is_none());
    assert!(!agent.verification.after_edit_verification_pending);
    assert!(!agent.verification.after_edit_verification_injected);
}

#[tokio::test]
async fn stale_verification_rearms_at_the_next_edit_quiet_point_even_when_policy_is_off() {
    let fixture = TestFixture::new();
    std::fs::write(
        fixture.project_root.join("Cargo.toml"),
        "[package]\nname='verify'\nversion='0.1.0'\n",
    )
    .unwrap();
    let mut agent = verification_agent_with_policy(&fixture, VerifyAfterEdit::Off);
    let check = crate::provider::ToolCall {
        id: "call-initial-check".to_string(),
        name: "bash".to_string(),
        arguments: r#"{"command":"cargo test"}"#.to_string(),
    };
    agent
        .record_verification_tool_result(
            &check,
            &command_result(0),
            crate::output::ToolExecutionStatus::Succeeded,
        )
        .await;
    assert_eq!(
        agent.verification_runs().last().unwrap().status,
        VerificationRunStatus::Passed
    );

    agent.note_typed_verification_worthy_mutation(vec!["src.rs".to_string()]);
    assert_eq!(
        agent.verification_runs().last().unwrap().status,
        VerificationRunStatus::Stale
    );

    let sink: SharedSink = Arc::new(StdoutSink);
    assert!(
        agent
            .maybe_verify_after_edit(&sink, CancellationToken::new())
            .await,
        "a stale run is a pending obligation independent of the default post-edit policy"
    );
    assert_eq!(agent.verification_runs().len(), 2);
    assert_eq!(
        agent.verification_runs().last().unwrap().status,
        VerificationRunStatus::Running
    );
}

/// The commands of the armed check run, in order.
fn armed_commands(agent: &Agent) -> Vec<String> {
    let run = agent.verification_runs().last().unwrap();
    run.checks
        .iter()
        .map(|check| check.command.clone())
        .collect()
}

#[tokio::test]
async fn in_a_workspace_the_affected_packages_are_checked_first() {
    let fixture = TestFixture::new();
    crate::packages::test_utils::write_shop(&fixture.project_root);
    let sink: SharedSink = Arc::new(StdoutSink);
    let mut agent = verification_agent_with_policy(&fixture, VerifyAfterEdit::On);
    agent.note_typed_verification_worthy_mutation(vec!["crates/web/src/lib.rs".into()]);
    agent.note_typed_verification_worthy_mutation(vec!["docs/web.md".into()]);
    assert!(
        agent
            .maybe_verify_after_edit(&sink, CancellationToken::new())
            .await
    );
    assert_eq!(
        armed_commands(&agent),
        ["cargo test -p shop-web", "cargo test"]
    );
    let note = agent.messages.last().map(message_content).unwrap();
    assert!(
        note.contains("1. Affected packages: \"cargo test -p shop-web\"\n2. Rust tests"),
        "{note}"
    );

    // It passes, then the project's own tests find something. The repair does
    // not have to repeat it.
    let check = |id: &str, command: &str| crate::provider::ToolCall {
        id: id.to_string(),
        name: "bash".to_string(),
        arguments: serde_json::json!({ "command": command }).to_string(),
    };
    let (passed, failed) = (command_result(0), command_result(101));
    for (call, result, status) in [
        (
            check("fast", "cargo test -p shop-web"),
            &passed,
            crate::output::ToolExecutionStatus::Succeeded,
        ),
        (
            check("full", "cargo test"),
            &failed,
            crate::output::ToolExecutionStatus::Failed,
        ),
    ] {
        agent
            .record_verification_tool_result(&call, result, status)
            .await;
    }
    agent.note_typed_verification_worthy_mutation(vec!["crates/web/src/lib.rs".into()]);
    assert_eq!(armed_commands(&agent), ["cargo test"]);
}

#[tokio::test]
async fn the_final_gate_accepts_a_whole_run_of_the_agent() {
    for (command, folder, gate) in [
        ("cargo test --workspace", None, false),
        ("cargo test -p shop-web && cargo test", None, false),
        ("cargo test -p shop-web", None, true),
        // The same words in a package test only that package.
        ("cargo test", Some("crates/web"), true),
    ] {
        let fixture = TestFixture::new();
        crate::packages::test_utils::write_shop(&fixture.project_root);
        init_repo(&fixture.project_root);
        commit_file(&fixture.project_root, "note.txt", "one\n", "baseline");
        let sink: SharedSink = Arc::new(StdoutSink);
        let mut agent = verification_agent_with_policy(&fixture, VerifyAfterEdit::On);
        agent.note_typed_verification_worthy_mutation(vec!["crates/web/src/lib.rs".into()]);
        let mut arguments = serde_json::json!({ "command": command });
        if let Some(folder) = folder {
            arguments["workdir"] = folder.into();
        }
        let call = crate::provider::ToolCall {
            id: "whole".to_string(),
            name: "bash".to_string(),
            arguments: arguments.to_string(),
        };
        agent
            .record_verification_tool_result(
                &call,
                &command_result(0),
                crate::output::ToolExecutionStatus::Succeeded,
            )
            .await;
        let armed = agent
            .maybe_verify_after_edit(&sink, CancellationToken::new())
            .await;
        assert_eq!(armed, gate, "{command} in {folder:?}");
    }
}

#[tokio::test]
async fn a_requested_check_counts_however_it_is_written() {
    const OUTPUT: &str =
        "test result: ok. 3 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out";
    for (command, folder, status) in [
        (
            "cargo test 2>&1 | tail -15",
            None,
            VerificationCheckStatus::Passed,
        ),
        (
            "cargo test --workspace",
            None,
            VerificationCheckStatus::Passed,
        ),
        (
            "cargo test -p shop-web",
            None,
            VerificationCheckStatus::Pending,
        ),
        (
            "cargo test",
            Some("crates/web"),
            VerificationCheckStatus::Pending,
        ),
    ] {
        let fixture = TestFixture::new();
        crate::packages::test_utils::write_shop(&fixture.project_root);
        init_repo(&fixture.project_root);
        commit_file(&fixture.project_root, "note.txt", "one\n", "baseline");
        let mut agent = verification_agent(&fixture);
        let checks = vec![VerificationCheck {
            name: "Rust tests".to_string(),
            command: "cargo test".to_string(),
        }];
        agent
            .begin_verification_run(VerificationKind::Test, &checks, "verify")
            .await;
        let mut arguments = serde_json::json!({ "command": command });
        if let Some(folder) = folder {
            arguments["workdir"] = folder.into();
        }
        let call = crate::provider::ToolCall {
            id: "check".to_string(),
            name: "bash".to_string(),
            arguments: arguments.to_string(),
        };
        let result = ToolOutput::Command {
            rendered: OUTPUT.to_string(),
            stdout: OUTPUT.to_string(),
            stderr: String::new(),
            exit_code: Some(0),
            timed_out: false,
            truncation: None,
        };
        agent
            .record_verification_tool_result(
                &call,
                &result,
                crate::output::ToolExecutionStatus::Succeeded,
            )
            .await;
        let run = agent.verification_runs().last().unwrap();
        assert_eq!(run.checks[0].status, status, "{command} in {folder:?}");
    }
}

#[tokio::test]
async fn the_usual_time_is_learned_from_every_way_to_write_a_check() {
    let fixture = TestFixture::new();
    crate::packages::test_utils::write_shop(&fixture.project_root);
    let mut agent = verification_agent(&fixture);
    let _storage = remember_checks(
        &mut agent,
        &[
            ("cargo test", 240_000, false),
            ("cargo test --workspace", 240_000, false),
            ("cargo test 2>&1 | tail -40", 240_000, false),
            // Another check.
            ("cargo test -p shop-web", 1_000, false),
        ],
    )
    .await;
    let history = agent.check_history().await;
    assert_eq!(
        history.usual_duration("cargo test"),
        Some(std::time::Duration::from_secs(240))
    );
    assert_eq!(history.usual_duration("cargo test -p shop-web"), None);
}

#[tokio::test]
async fn the_first_edit_names_the_packages_to_check_meanwhile() {
    const PACKAGES: &str = "These files belong to: shop-api. Used by: shop-cli, shop-web. While you work, check only these packages: `cargo test -p shop-api -p shop-cli -p shop-web`.";
    for (policy, end) in [
        (VerifyAfterEdit::On, "follow when you finish."),
        (VerifyAfterEdit::Off, "once at the end."),
    ] {
        let fixture = TestFixture::new();
        crate::packages::test_utils::write_shop(&fixture.project_root);
        let mut agent = verification_agent_with_policy(&fixture, policy);
        let count = agent.messages.len();
        agent.note_affected_packages().await;
        assert_eq!(agent.messages.len(), count, "nothing was edited yet");
        for _ in 0..2 {
            agent.note_typed_verification_worthy_mutation(vec!["crates/api/src/lib.rs".into()]);
            agent.note_affected_packages().await;
        }
        assert_eq!(agent.messages.len(), count + 1, "it says so once");
        let note = agent.messages.last().map(message_content).unwrap();
        assert!(note.contains(PACKAGES) && note.contains(end), "{note}");
    }
}

#[tokio::test]
async fn quick_checks_and_wide_changes_need_no_choice_of_packages() {
    for (ms, path) in [
        (4_000, "crates/api/src/lib.rs"),
        (240_000, "Cargo.toml"),
        (240_000, "scripts/seed.py"),
    ] {
        let fixture = TestFixture::new();
        crate::packages::test_utils::write_shop(&fixture.project_root);
        let mut agent = verification_agent_with_policy(&fixture, VerifyAfterEdit::On);
        let _storage = remember_checks(&mut agent, &[("cargo test", ms, false); 3]).await;
        let count = agent.messages.len();
        agent.note_typed_verification_worthy_mutation(vec![path.into()]);
        agent.note_affected_packages().await;
        assert_eq!(agent.messages.len(), count, "{path}");
    }
}

#[tokio::test]
async fn how_long_the_checks_take_decides_what_comes_first() {
    for (ms, commands, advice) in [
        (4_000, vec!["cargo test"], None),
        (
            240_000,
            vec!["cargo test -p shop-web", "cargo test"],
            Some("\"cargo test\" usually takes about 4 min. Set `timeout` to 480."),
        ),
    ] {
        let fixture = TestFixture::new();
        crate::packages::test_utils::write_shop(&fixture.project_root);
        let sink: SharedSink = Arc::new(StdoutSink);
        let mut agent = verification_agent_with_policy(&fixture, VerifyAfterEdit::On);
        let _storage = remember_checks(&mut agent, &[("cargo test", ms, false); 3]).await;
        agent.note_typed_verification_worthy_mutation(vec!["crates/web/src/lib.rs".into()]);
        assert!(
            agent
                .maybe_verify_after_edit(&sink, CancellationToken::new())
                .await
        );
        assert_eq!(armed_commands(&agent), commands);
        let note = agent.messages.last().map(message_content).unwrap();
        match advice {
            Some(advice) => assert!(note.contains(advice), "{note}"),
            None => assert!(!note.contains("earlier runs"), "{note}"),
        }
    }
}

#[tokio::test]
async fn changes_that_may_reach_everything_get_only_the_full_checks() {
    for (paths, expected) in [
        (
            vec!["cli/src/main.rs"],
            vec!["cargo test -p shop-cli", "cargo test"],
        ),
        (vec!["cli/src/main.rs", "Cargo.toml"], vec!["cargo test"]),
        // A command changed files that nothing could name.
        (vec!["cli/src/main.rs", ""], vec!["cargo test"]),
    ] {
        let fixture = TestFixture::new();
        crate::packages::test_utils::write_shop(&fixture.project_root);
        let sink: SharedSink = Arc::new(StdoutSink);
        let mut agent = verification_agent_with_policy(&fixture, VerifyAfterEdit::On);
        for path in &paths {
            let changed = match *path {
                "" => Vec::new(),
                path => vec![path.to_owned()],
            };
            agent.note_bash_window_verification_worthy_mutation(changed, None);
        }
        assert!(
            agent
                .maybe_verify_after_edit(&sink, CancellationToken::new())
                .await
        );
        assert_eq!(armed_commands(&agent), expected, "{paths:?}");
    }
}

#[tokio::test]
async fn coding_run_executes_post_edit_verification_before_completing() {
    let fixture = TestFixture::new();
    init_repo(&fixture.project_root);
    commit_file(
        &fixture.project_root,
        "Cargo.toml",
        "[package]\nname='verify'\nversion='0.1.0'\n",
        "baseline",
    );
    let provider = MockProvider::new(vec![
        model_tool_response("call-write", "write", r#"{"title":"record a mutation"}"#),
        model_finished_response("coding done"),
        model_tool_response("call-test", "bash", r#"{"command":"cargo test"}"#),
        model_finished_response("verified"),
    ]);
    let requests = provider.requests();
    let mut config = crate::config::Config::empty();
    config.verification.after_edit = VerifyAfterEdit::On;
    let mut agent = Agent::builder(
        Box::new(provider),
        mutation_and_verification_registry(),
        empty_registry(),
        fixture.read_tracker.clone(),
        fixture.project_root.clone(),
    )
    .system_context(String::new())
    .config(Arc::new(config))
    .build()
    .unwrap();
    agent.set_self_review_mode(crate::self_review::SelfReviewMode::Off);
    let (_queue_sender, queue_receiver) = tokio::sync::mpsc::unbounded_channel();

    let result = agent
        .run_with_queue(
            crate::agent::UserInput::from_text("make a change"),
            CancellationToken::new(),
            Arc::new(StdoutSink),
            queue_receiver,
        )
        .await
        .unwrap();

    assert_eq!(result, AgentRunResult::Completed("verified".to_string()));
    assert_eq!(requests.lock().await.len(), 4);
    let run = agent.verification_runs().last().unwrap();
    assert_eq!(run.status, VerificationRunStatus::Passed);
    assert_eq!(run.checks[0].tool_call_id.as_deref(), Some("call-test"));
}

#[tokio::test]
async fn coding_run_finishes_review_repairs_before_starting_one_final_gate() {
    let fixture = TestFixture::new();
    init_repo(&fixture.project_root);
    commit_file(
        &fixture.project_root,
        "Cargo.toml",
        "[package]\nname='verify'\nversion='0.1.0'\n",
        "baseline manifest",
    );
    commit_file(
        &fixture.project_root,
        "src.rs",
        "fn baseline() {}\n",
        "baseline source",
    );
    let provider = MockProvider::new(vec![
        model_tool_response("call-write", "write", r#"{"path":"src.rs"}"#),
        model_finished_response("implementation complete"),
        model_tool_response("call-repair", "write", r#"{"path":"src.rs"}"#),
        model_tool_response(
            "call-duplicate-review",
            "agent",
            r#"{"agent":"review","prompt":"review the repaired implementation"}"#,
        ),
        model_finished_response("Fixed the invariant violation from review."),
        model_tool_response("call-test", "bash", r#"{"command":"cargo test"}"#),
        model_finished_response("verified"),
    ]);
    let requests = provider.requests();
    let mut config = crate::config::Config::empty();
    config.verification.after_edit = VerifyAfterEdit::On;
    let mut agent = Agent::builder(
        Box::new(provider),
        review_and_verification_registry(fixture.project_root.clone()),
        empty_registry(),
        fixture.read_tracker.clone(),
        fixture.project_root.clone(),
    )
    .system_context(String::new())
    .config(Arc::new(config))
    .build()
    .unwrap();
    agent.set_self_review_mode(crate::self_review::SelfReviewMode::On);
    let (_queue_sender, queue_receiver) = tokio::sync::mpsc::unbounded_channel();

    let result = agent
        .run_with_queue(
            crate::agent::UserInput::from_text("make a reviewable change"),
            CancellationToken::new(),
            Arc::new(StdoutSink),
            queue_receiver,
        )
        .await
        .unwrap();

    assert_eq!(result, AgentRunResult::Completed("verified".to_string()));
    let requests = requests.lock().await;
    assert_eq!(requests.len(), 7);
    let duplicate_review_result = requests[4]
        .iter()
        .find(|message| {
            matches!(message, ChatCompletionRequestMessage::Tool(_))
                && message_content(message).contains("automatic review pass is already complete")
        })
        .map(message_content);
    assert!(
        duplicate_review_result.is_some(),
        "the rejected duplicate review result must be returned before repairs complete: {:?}",
        requests[4]
    );
    assert_eq!(agent.self_review_runs().len(), 1);
    assert_eq!(
        agent.self_review_runs()[0].disposition,
        Some(crate::self_review::SelfReviewDisposition::Fixed)
    );
    assert_eq!(agent.verification_runs().len(), 1);
    assert_eq!(
        agent.verification_runs()[0].status,
        VerificationRunStatus::Passed
    );
}

fn check_workflow(commands: &[&str]) -> crate::verification::VerificationWorkflow {
    crate::verification::VerificationWorkflow {
        kind: VerificationKind::Test,
        checks: commands
            .iter()
            .map(|command| VerificationCheck {
                name: (*command).to_string(),
                command: (*command).to_string(),
            })
            .collect(),
        prompt: format!("Run the tests: {}", commands.join(", ")),
    }
}

fn check_agent(fixture: &TestFixture, results: Vec<ToolOutput>) -> Agent {
    init_repo(&fixture.project_root);
    commit_file(
        &fixture.project_root,
        "Cargo.toml",
        "[workspace]\n",
        "baseline",
    );
    // A provider without a script fails on any call: checks must make none.
    Agent::builder(
        MockProvider::empty(),
        scripted_verification_registry(results),
        empty_registry(),
        fixture.read_tracker.clone(),
        fixture.project_root.clone(),
    )
    .system_context(String::new())
    .build()
    .unwrap()
}

async fn run_check_workflow(
    agent: &mut Agent,
    workflow: &crate::verification::VerificationWorkflow,
) -> AgentRunResult {
    agent
        .run_checks(
            crate::agent::UserInput::from_text(workflow.prompt.clone()),
            workflow,
            CancellationToken::new(),
            Arc::new(StdoutSink),
        )
        .await
        .unwrap()
}

#[tokio::test]
async fn a_check_run_reports_a_failure_and_still_runs_the_rest() {
    let fixture = TestFixture::new();
    let mut agent = check_agent(
        &fixture,
        vec![command_failure("error: expected alpha"), command_result(0)],
    );
    let earlier = agent.messages.len();
    let workflow = check_workflow(&["cargo test unit", "npm test @scope/e2e"]);

    let result = run_check_workflow(&mut agent, &workflow).await;

    let AgentRunResult::Completed(text) = result else {
        panic!("{result:?}");
    };
    assert!(text.starts_with("Tests failed."), "{text}");
    assert!(text.contains("`cargo test unit`: failed"), "{text}");
    assert!(text.contains("`npm test @scope/e2e`: passed"), "{text}");
    let run = agent.verification_runs().last().unwrap();
    assert_eq!(run.status, VerificationRunStatus::Failed);
    assert_eq!(run.checks[0].status, VerificationCheckStatus::Failed);
    assert!(run.checks[0].last_failure_signature.is_some());
    assert_eq!(run.checks[1].status, VerificationCheckStatus::Passed);
    assert_eq!(run.repair_attempts, 0);

    // The chat keeps its history and gains one closed tool exchange.
    let added = &agent.messages[earlier..];
    let shape = added
        .iter()
        .filter_map(|message| match message {
            ChatCompletionRequestMessage::User(_) => Some("user"),
            ChatCompletionRequestMessage::Assistant(_) => Some("assistant"),
            ChatCompletionRequestMessage::Tool(_) => Some("tool"),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(shape, ["user", "assistant", "tool", "tool", "assistant"]);
    assert!(!format!("{added:?}").contains("recovery event"));
}

#[tokio::test]
async fn an_asked_for_check_reruns_unchanged_failures_without_blocking() {
    let fixture = TestFixture::new();
    let mut agent = check_agent(
        &fixture,
        vec![
            command_failure("error: expected alpha"),
            command_failure("error: expected alpha"),
            command_failure("error: expected alpha"),
            command_result(0),
        ],
    );
    let workflow = check_workflow(&["cargo test"]);
    for _ in 0..3 {
        run_check_workflow(&mut agent, &workflow).await;
        let run = agent.verification_runs().last().unwrap();
        assert_eq!(run.status, VerificationRunStatus::Failed);
        assert_eq!(run.checks[0].attempt_count, 1, "every request runs it");
    }
    run_check_workflow(&mut agent, &workflow).await;
    let run = agent.verification_runs().last().unwrap();
    assert_eq!(run.status, VerificationRunStatus::Passed);
}

/// Files a finished check run wrote are not work done for a later "continue".
#[tokio::test]
async fn continue_after_a_finished_check_run_needs_an_action() {
    let fixture = TestFixture::new();
    let mut agent = check_agent(&fixture, vec![command_result(0)]);
    run_check_workflow(&mut agent, &check_workflow(&["cargo test"])).await;
    agent.note_completion_workspace_mutation();

    agent.begin_inferred_completion_task("continue");

    let verdict = agent.completion_guard_verdict("Everything is done.").await;
    assert!(
        matches!(
            &verdict,
            crate::agent::completion::CompletionGuardVerdict::Reject(failure)
                if failure.gaps == [crate::agent::CompletionGap::RequestedActionMissing]
        ),
        "{verdict:?}"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn rewind_checkpoint_failures_emit_safe_guidance_for_chat_and_checks() {
    for (operation, checks) in [("INSERT", false), ("UPDATE", false), ("UPDATE", true)] {
        let fixture = TestFixture::new();
        let db = crate::storage::test_utils::TestStorage::new().await;
        let session = db.start_session().await;
        let mut tx = db.storage.begin_write().await.unwrap();
        let trigger = if operation == "INSERT" {
            "CREATE TRIGGER reject_checkpoint BEFORE INSERT ON turn_checkpoints
             BEGIN SELECT RAISE(ABORT, 'private checkpoint marker'); END"
        } else {
            "CREATE TRIGGER reject_checkpoint BEFORE UPDATE ON turn_checkpoints
             BEGIN SELECT RAISE(ABORT, 'private checkpoint marker'); END"
        };
        sqlx::query(trigger).execute(&mut *tx).await.unwrap();
        tx.commit().await.unwrap();

        let mut agent = if checks {
            check_agent(&fixture, vec![command_result(0)])
        } else {
            Agent::builder(
                Box::new(MockProvider::new(vec![Ok(StreamedResponse {
                    content: "A renderer.".into(),
                    terminal: crate::provider::StreamTerminal::Completed(
                        crate::provider::FinishReason::Stop,
                    ),
                    ..StreamedResponse::default()
                })])),
                empty_registry(),
                empty_registry(),
                fixture.read_tracker.clone(),
                fixture.project_root.clone(),
            )
            .build()
            .unwrap()
        };
        agent.enable_session_checkpoints(db.storage.clone());
        agent.set_execution_lane(crate::agent::ExecutionLane::parent(session.to_string()));
        let mut input = crate::agent::UserInput::from_text("What is this module?");
        input.checkpoint_position = Some(0);
        let sink = Arc::new(CaptureSink::default());
        let result = if checks {
            let workflow = check_workflow(&["cargo test"]);
            input.text = workflow.prompt.clone();
            agent
                .run_checks(input, &workflow, CancellationToken::new(), sink.clone())
                .await
        } else {
            agent
                .run_input(input, CancellationToken::new(), sink.clone())
                .await
        }
        .unwrap();

        // A missing rewind point does not change the result of the work.
        assert!(matches!(result, AgentRunResult::Completed(_)), "{result:?}");
        let notices = sink.statuses();
        assert!(
            !notices
                .iter()
                .any(|text| text.contains("private checkpoint marker")
                    || text.contains("error returned from database"))
        );
        assert!(
            notices.iter().any(|text| text.contains("checkpoint")
                && text.contains("/rewind")
                && text.contains("/doctor")),
            "{notices:?}"
        );
        let points = db.storage.turn_checkpoint_summaries(session).await.unwrap();
        if operation == "INSERT" {
            assert!(points.is_empty());
        } else {
            assert_eq!(points.len(), 1);
            assert!(!points[0].journal_ready);
        }
    }
}

#[tokio::test]
async fn a_stopped_check_run_leaves_a_valid_conversation() {
    let fixture = TestFixture::new();
    let mut agent = check_agent(&fixture, vec![command_result(0)]);
    let workflow = check_workflow(&["cargo test"]);
    let cancelled = CancellationToken::new();
    cancelled.cancel();

    let result = agent
        .run_checks(
            crate::agent::UserInput::from_text(workflow.prompt.clone()),
            &workflow,
            cancelled,
            Arc::new(StdoutSink),
        )
        .await
        .unwrap();

    assert!(matches!(result, AgentRunResult::Interrupted(_)));
    assert!(matches!(
        agent.messages.last(),
        Some(ChatCompletionRequestMessage::Assistant(_))
    ));
    assert_ne!(
        agent.verification_runs().last().unwrap().status,
        VerificationRunStatus::Passed
    );
}

#[tokio::test]
async fn the_plan_agent_cannot_run_checks() {
    let fixture = TestFixture::new();
    let mut agent = check_agent(&fixture, vec![command_result(0)]);
    let _ = agent.set_mode(AgentMode::Planning);
    let workflow = check_workflow(&["cargo test"]);

    let refused = agent
        .run_checks(
            crate::agent::UserInput::from_text(workflow.prompt.clone()),
            &workflow,
            CancellationToken::new(),
            Arc::new(StdoutSink),
        )
        .await;

    assert!(refused.is_err());
    assert!(agent.verification_runs().is_empty());
}

fn make_recipe_result(code: i32) -> ToolOutput {
    let mut result = command_result(code);
    if let ToolOutput::Command { stdout, .. } = &mut result {
        *stdout = "./check\n".into();
    }
    result
}

#[tokio::test]
async fn go_test_in_a_checkout_cannot_ignore_its_own_flags() {
    use crate::output::ToolExecutionStatus::Succeeded;

    let fixture = TestFixture::new();
    let mut agent = verification_agent(&fixture);
    agent.sandbox = agent.sandbox().for_checkout(
        &fixture.project_root,
        None,
        [("GOFLAGS".into(), "-list=.".into())].into(),
    );
    let call = test_tool_call("native", "bash", r#"{"command":"go test ./..."}"#);
    let mut result = command_result(0);
    if let ToolOutput::Command { stdout, .. } = &mut result {
        *stdout = "TestTotal\nok  \texample/cart\t0.02s\n".into();
    }
    agent
        .capture_pending_verification_bindings(std::slice::from_ref(&call))
        .await;
    agent
        .record_verification_tool_result(&call, &result, Succeeded)
        .await;
    agent.revalidate_verification_for_delivery(0).await;
    let run = agent.verification_runs().last().unwrap();
    assert_eq!(run.checks[0].status, VerificationCheckStatus::Pending);
    assert_eq!(run.status, VerificationRunStatus::Incomplete);
}

#[tokio::test]
async fn make_test_in_a_checkout_must_account_for_its_own_flags() {
    use crate::output::ToolExecutionStatus::{Failed, Succeeded};
    use VerificationCheckStatus::{Failed as CheckFailed, Pending};

    let fixture = TestFixture::new();
    fixture.create_file("Makefile", ".PHONY: test\ntest:\n\t./check\n");
    let call = test_tool_call("native", "bash", r#"{"command":"make test"}"#);
    for (flag, code, status, expected) in [
        ("MAKEFLAGS", 0, Succeeded, Pending),
        ("GNUMAKEFLAGS", 0, Succeeded, Pending),
        ("MFLAGS", 0, Succeeded, Pending),
        ("MAKEFLAGS", 2, Failed, CheckFailed),
    ] {
        let mut agent = verification_agent(&fixture);
        agent.sandbox = agent.sandbox().for_checkout(
            &fixture.project_root,
            None,
            [(flag.into(), "n".into())].into(),
        );
        // A dry run and a successful recipe can print the same command.
        let result = make_recipe_result(code);
        agent
            .capture_pending_verification_bindings(std::slice::from_ref(&call))
            .await;
        agent
            .record_verification_tool_result(&call, &result, status)
            .await;
        agent.revalidate_verification_for_delivery(0).await;
        let run = &agent.verification_runs()[0];
        assert_eq!(run.checks[0].status, expected, "{flag}");
        assert_eq!(run.checks[0].exit_code, Some(code));
        assert_eq!(
            run.status,
            if code == 0 {
                VerificationRunStatus::Incomplete
            } else {
                VerificationRunStatus::Failed
            }
        );
    }
}

#[tokio::test]
async fn make_test_binds_the_command_result_to_the_project_and_rejects_stale_sources() {
    use crate::output::ToolExecutionStatus::{Failed, Skipped, Succeeded};

    let fixture = TestFixture::new();
    fixture.create_file("Makefile", ".PHONY: test\ntest:\n\t./check\n");
    fixture.create_file("stock.c", "int stock = 1;\n");
    let call = test_tool_call("native", "bash", r#"{"command":"make test"}"#);
    for (status, result, expected) in [
        (Failed, command_result(2), false),
        (Skipped, command_result(0), false),
        (
            Succeeded,
            ToolOutput::Text("make test passed".into()),
            false,
        ),
        (Succeeded, command_result(0), false),
        (Succeeded, make_recipe_result(0), true),
    ] {
        let mut agent = verification_agent(&fixture);
        agent
            .capture_pending_verification_bindings(std::slice::from_ref(&call))
            .await;
        agent
            .record_verification_tool_result(&call, &result, status)
            .await;
        agent.revalidate_verification_for_delivery(0).await;
        let run = agent
            .verification_runs()
            .last()
            .expect("observed make test");
        assert_eq!(run.kind, VerificationKind::Test);
        assert_eq!(
            run.status == VerificationRunStatus::Passed,
            expected,
            "{run:?}"
        );
        if expected {
            assert_eq!(run.checks[0].command, "make test");
            assert_eq!(run.checks[0].exit_code, Some(0));
            assert_eq!(run.observed_final_workspace, Some(true));
            fixture.create_file("stock.c", "int stock = 2;\n");
            agent.revalidate_verification_for_delivery(0).await;
            assert_eq!(
                agent.verification_runs()[0].status,
                VerificationRunStatus::Stale
            );
        }
    }
}

#[tokio::test]
async fn unittest_without_bytecode_records_full_command_until_the_next_edit() {
    use crate::agent::completion::CompletionGuardVerdict;

    let fixture = TestFixture::new();
    init_repo(&fixture.project_root);
    commit_file(&fixture.project_root, "store.py", "before\n", "baseline");
    let mut agent = verification_agent(&fixture);
    agent.begin_inferred_completion_task("Run the tests");
    let command = "python3 -B -m unittest && git diff --check && git diff --stat && git diff -- store.py test_orders.py";
    let call = test_tool_call(
        "unit",
        "bash",
        &serde_json::json!({"command": command}).to_string(),
    );
    agent
        .capture_pending_verification_bindings(std::slice::from_ref(&call))
        .await;
    let mut output = command_result(0);
    if let ToolOutput::Command { stderr, .. } = &mut output {
        *stderr = "Ran 2 tests in 0.004s\n\nOK\n".into();
    }
    agent
        .record_verification_tool_result(
            &call,
            &output,
            crate::output::ToolExecutionStatus::Succeeded,
        )
        .await;
    let check = &agent
        .verification_runs()
        .last()
        .expect("observed test")
        .checks[0];
    assert_eq!(check.command, command);
    assert_eq!(
        check.status,
        crate::verification::VerificationCheckStatus::Passed
    );
    // The coordinator records the successful bash action separately from its check result.
    agent.note_completion_action();
    let verdict = agent.completion_guard_verdict("All tests passed.").await;
    assert!(
        matches!(verdict, CompletionGuardVerdict::Accept),
        "unexpected verdict {verdict:?}, evidence {:?}",
        agent.completion_verification_evidence()
    );
    std::fs::write(fixture.project_root.join("store.py"), "after\n").unwrap();
    agent.revalidate_verification_for_delivery(0).await;
    assert!(matches!(
        agent.completion_guard_verdict("All tests passed.").await,
        CompletionGuardVerdict::Reject(_)
    ));
}
