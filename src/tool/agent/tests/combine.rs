//! Batches whose results are combined into one.

use serde_json::{Value, json};

use super::checkouts::{Project, ScriptProvider, bash, read, signal, step, task, wait, write};
use super::*;
use crate::output::ToolExecutionStatus;
use crate::recovery::{discard, merge};
use crate::storage::{CheckoutOutcome, RecoveryState};
use crate::tool::ToolWorkspaceEffect;
use crate::verification::FinalResult;

/// Fails once both files exist, unless a third one makes up for it.
const TOGETHER: &str =
    "[verification]\ntest = [\"test ! -e one.txt || test ! -e two.txt || test -e fix.txt\"]\n";
const CHECK: &str = "test ! -e one.txt || test ! -e two.txt || test -e fix.txt";

pub(super) fn answer() -> Value {
    step("@answer", Value::Null)
}

fn on_line(text: &str) -> Vec<Value> {
    vec![read("tracked.txt"), write("tracked.txt", text)]
}

pub(super) fn limited(mut task: Value, paths: &[&str]) -> Value {
    task["paths"] = json!(paths);
    task
}

#[tokio::test]
async fn results_that_fit_wait_as_one_and_each_stays_readable() {
    let project = Project::new("[verification]\ntest = [\"cat one.txt two.txt\"]\n").await;
    let before = project.state();
    let report = project
        .combine(vec![
            task("two", "writer", &["one"], vec![write("two.txt", "2\n")]),
            task("one", "writer", &[], vec![write("one.txt", "1\n")]),
            task("line", "writer", &[], on_line("changed\n")),
        ])
        .await;
    assert_eq!(
        report.status,
        ToolExecutionStatus::Succeeded,
        "{}",
        report.text
    );
    assert_eq!(report.effect, ToolWorkspaceEffect::AwaitsMerge);
    assert!(
        report.text.starts_with(
            "3 of 3 tasks succeeded.\n\nCombined the results of 'one', 'two', 'line'."
        ),
        "{}",
        report.text
    );
    assert!(report.text.contains("Checks: `cat one.txt two.txt` passed"));
    assert_eq!(project.state(), before);

    // Only the combined result still waits.
    let [combined] = project.settled(1).await.try_into().unwrap();
    assert_eq!(combined.task_id, "combined");
    assert_eq!(combined.outcome, Some(CheckoutOutcome::Succeeded));
    assert_eq!(combined.checks[0].result, FinalResult::Passed);
    let storage = &project.db.storage;
    let parts = storage.parts_of(&combined.recovery_id).await.unwrap();
    assert_eq!(parts.len(), 3);
    for part in &parts {
        let point = storage.recovery_point(&part.recovery_id).await.unwrap();
        assert_eq!(
            (point.state, point.worktree_path),
            (RecoveryState::Merged, None)
        );
        let stat = project.git(&[
            "diff",
            "--stat",
            &point.baseline_ref,
            &point.result_ref.unwrap(),
        ]);
        assert!(stat.contains("1 file changed"), "{stat}");
    }

    merge(storage, &combined.recovery_id).await.unwrap();
    assert_eq!(project.file("one.txt"), "1\n");
    assert_eq!(project.file("two.txt"), "2\n");
    assert_eq!(project.file("tracked.txt"), "changed\n");
    assert_eq!(project.git(&["for-each-ref", "refs/bonsai"]), "");
}

#[tokio::test]
async fn a_conflict_goes_back_to_the_agent_that_wrote_it() {
    let project = Project::new("").await;
    let mut second = on_line("second\n");
    second.extend([
        answer(),
        read("tracked.txt"),
        write("tracked.txt", "first and second\n"),
    ]);
    let report = project
        .combine(vec![
            task("first", "writer", &[], on_line("first\n")),
            task("second", "writer", &[], second),
            task(
                "third",
                "writer",
                &["second"],
                vec![write("three.txt", "3\n")],
            ),
        ])
        .await;
    assert!(
        report
            .text
            .contains("Combined the results of 'first', 'second', 'third'."),
        "{}",
        report.text
    );
    let summary = crate::tool::batch_summary(&report.text);
    assert!(
        summary.contains("No combined checks recorded."),
        "{summary}"
    );
    assert!(!summary.contains("Task checks ·"), "{summary}");
    let seen = project.script.results("second").join("\n");
    assert!(
        seen.contains("<<<<<<<") && seen.contains("first") && seen.contains(">>>>>>>"),
        "{seen}"
    );
    project.told("'second' conflicts with the others in `tracked.txt`. Sending it back to its agent (1 of 2).").await;
    let [combined] = project.settled(1).await.try_into().unwrap();
    // The combined result says what the repair cost.
    assert!(combined.usage.unwrap().prompt_tokens > 0);
    merge(&project.db.storage, &combined.recovery_id)
        .await
        .unwrap();
    assert_eq!(project.file("tracked.txt"), "first and second\n");
    assert_eq!(project.file("three.txt"), "3\n");
}

#[tokio::test]
async fn a_task_that_builds_on_results_in_conflict_starts_once_they_fit() {
    let project = Project::new("").await;
    let mut second = on_line("second\n");
    second.extend([
        answer(),
        read("tracked.txt"),
        write("tracked.txt", "first and second\n"),
    ]);
    let report = project
        .combine(vec![
            task("first", "writer", &[], on_line("first\n")),
            task("second", "writer", &[], second),
            task(
                "third",
                "writer",
                &["first", "second"],
                on_line("all three\n"),
            ),
            task("fourth", "writer", &["third"], on_line("all four\n")),
        ])
        .await;
    assert!(
        report.text.starts_with(
            "4 of 4 tasks succeeded.\n\nCombined the results of 'first', 'second', 'third', 'fourth'."
        ),
        "{}",
        report.text
    );
    let read = project.script.results("third").join("\n");
    assert!(read.contains("first and second"), "{read}");
    let [combined] = project.settled(1).await.try_into().unwrap();
    merge(&project.db.storage, &combined.recovery_id)
        .await
        .unwrap();
    assert_eq!(project.file("tracked.txt"), "all four\n");
    assert_eq!(project.git(&["for-each-ref", "refs/bonsai"]), "");
}

#[tokio::test]
async fn files_that_checks_leave_behind_neither_conflict_nor_land() {
    let project = Project::new("").await;
    let cache = |text: &str| bash(&format!("mkdir -p cache && echo {text} > cache/built"));
    let line = |text: &str| [read("tracked.txt"), write("tracked.txt", text)];
    let (mut first, mut second) = (line("first\n").to_vec(), line("second\n").to_vec());
    first.push(cache("one"));
    second.extend([cache("two"), answer()]);
    second.extend(line("first and second\n"));
    second.push(cache("three"));
    let paths = ["tracked.txt"];
    let report = project
        .combine(vec![
            limited(task("first", "writer", &[], first), &paths),
            limited(task("second", "writer", &[], second), &paths),
            limited(
                task(
                    "third",
                    "writer",
                    &["first", "second"],
                    vec![write("three.txt", "3\n"), cache("four")],
                ),
                &["three.txt"],
            ),
        ])
        .await;
    assert_eq!(
        report.status,
        ToolExecutionStatus::Succeeded,
        "{}",
        report.text
    );
    project
        .told("'second' conflicts with the others in `tracked.txt`. Sending it back to its agent (1 of 2).")
        .await;
    assert!(
        report
            .text
            .contains("New files that no task was meant to write are not in it: `cache/built`."),
        "{}",
        report.text
    );
    let [combined] = project.settled(1).await.try_into().unwrap();
    merge(&project.db.storage, &combined.recovery_id)
        .await
        .unwrap();
    assert_eq!(project.file("tracked.txt"), "first and second\n");
    assert_eq!(project.file("three.txt"), "3\n");
    assert!(!project.root.join("cache").exists());
}

#[tokio::test]
async fn a_task_that_builds_on_a_result_that_never_fits_does_not_start() {
    let project = Project::new("").await;
    let report = project
        .combine(vec![
            task("first", "writer", &[], on_line("first\n")),
            task("second", "writer", &[], on_line("second\n")),
            task(
                "third",
                "writer",
                &["first", "second"],
                vec![write("three.txt", "3\n")],
            ),
            task(
                "fourth",
                "writer",
                &["third"],
                vec![write("four.txt", "4\n")],
            ),
        ])
        .await;
    // The summary, which is all the user reads, names both.
    assert!(
        report.text.starts_with(
            "2 of 4 tasks succeeded.\n
- 'third' was skipped. Not started: the result of 'second' does not fit the others.
- 'fourth' was skipped. Not started: the result of 'second' does not fit the others.\n
Combined the results of 'first'."
        ),
        "{}",
        report.text
    );
    assert!(project.script.results("third").is_empty());
    assert_eq!(report.completed_plan_tasks, ["first"]);
}

#[tokio::test]
async fn a_result_that_never_fits_is_left_out_with_what_builds_on_it() {
    let project = Project::new("").await;
    let before = project.state();
    let report = project
        .combine(vec![
            task("first", "writer", &[], on_line("first\n")),
            task("second", "writer", &[], on_line("second\n")),
            task(
                "third",
                "writer",
                &["second"],
                vec![write("three.txt", "3\n")],
            ),
            task("fourth", "writer", &[], vec![write("four.txt", "4\n")]),
        ])
        .await;
    assert_eq!(report.status, ToolExecutionStatus::Failed);
    let text = &report.text;
    assert!(
        text.contains("Combined the results of 'first', 'fourth'."),
        "{text}"
    );
    assert!(
        text.contains("- 'second' conflicts with the others in `tracked.txt` after 2 repairs."),
        "{text}"
    );
    assert!(text.contains("- 'third' builds on 'second'."), "{text}");
    assert_eq!(project.state(), before);

    let open = project.settled(3).await;
    let mut names: Vec<&str> = open.iter().map(|open| &*open.task_id).collect();
    names.sort_unstable();
    assert_eq!(names, ["combined", "second", "third"]);
    let combined = open.iter().find(|open| open.task_id == "combined");
    merge(&project.db.storage, &combined.unwrap().recovery_id)
        .await
        .unwrap();
    // Nothing of the failed attempts is in the combined result.
    assert_eq!(project.file("tracked.txt"), "first\n");
    assert_eq!(project.file("four.txt"), "4\n");
    assert!(!project.root.join("three.txt").exists());
}

#[tokio::test]
async fn checks_that_passed_alone_run_again_on_the_combined_files() {
    let project = Project::new(TOGETHER).await;
    let report = project
        .combine(vec![
            task(
                "one",
                "writer",
                &[],
                vec![write("one.txt", "1\n"), bash(CHECK)],
            ),
            task(
                "two",
                "writer",
                &[],
                vec![
                    write("two.txt", "2\n"),
                    bash(CHECK),
                    answer(),
                    write("fix.txt", "fixed\n"),
                ],
            ),
        ])
        .await;
    assert_eq!(
        report.status,
        ToolExecutionStatus::Succeeded,
        "{}",
        report.text
    );
    project
        .told(&format!(
            "'two' makes `{CHECK}` fail. Sending it back to its agent (1 of 2)."
        ))
        .await;
    let [combined] = project.settled(1).await.try_into().unwrap();
    merge(&project.db.storage, &combined.recovery_id)
        .await
        .unwrap();
    assert_eq!(project.file("fix.txt"), "fixed\n");
}

#[tokio::test]
async fn batch_checks_run_in_each_directory_that_passed_alone() {
    const COMMAND: &str = "test ! -e blocked || test -e repaired";
    let project = Project::new(&format!("[verification]\ntest = [\"{COMMAND}\"]\n")).await;
    let check = |dir: &str| step("bash", json!({"command": COMMAND, "workdir": dir}));
    let report = project
        .combine(vec![
            task(
                "first",
                "writer",
                &[],
                vec![
                    write("a/source", "one\n"),
                    write("b/source", "two\n"),
                    check("a"),
                    check("b"),
                ],
            ),
            task(
                "second",
                "writer",
                &[],
                vec![
                    write("a/blocked", "change\n"),
                    answer(),
                    write("a/repaired", "fixed\n"),
                ],
            ),
        ])
        .await;
    assert_eq!(
        report.status,
        ToolExecutionStatus::Succeeded,
        "{}",
        report.text
    );
    for folder in ["a", "b"] {
        assert!(
            report
                .section("first")
                .contains(&format!("`{COMMAND} (in {folder})` passed")),
            "{}",
            report.text
        );
    }
    project
        .told(&format!(
            "'second' makes `{COMMAND} (in a)` fail. Sending it back to its agent (1 of 2)."
        ))
        .await;
    let [combined] = project.settled(1).await.try_into().unwrap();
    merge(&project.db.storage, &combined.recovery_id)
        .await
        .unwrap();
    assert_eq!(project.file("a/repaired"), "fixed\n");
}

#[tokio::test]
async fn batch_checks_run_again_after_outside_files_are_left_out() {
    const COMMAND: &str = "test -e extra.txt || grep -q fixed feature.txt";
    let project = Project::new(&format!("[verification]\ntest = [\"{COMMAND}\"]\n")).await;
    let report = project
        .combine(vec![
            limited(
                task(
                    "first",
                    "writer",
                    &[],
                    vec![
                        write("feature.txt", "initial\n"),
                        bash("echo leftover > extra.txt"),
                        bash(COMMAND),
                        answer(),
                        // A repair may produce another out-of-scope file too.
                        bash("echo leftover > extra.txt"),
                        answer(),
                        read("feature.txt"),
                        write("feature.txt", "fixed\n"),
                    ],
                ),
                &["feature.txt"],
            ),
            task("reader", "explore", &[], vec![read("tracked.txt")]),
        ])
        .await;
    assert_eq!(
        report.status,
        ToolExecutionStatus::Succeeded,
        "{}",
        report.text
    );
    project
        .told(&format!(
            "'first' makes `{COMMAND}` fail. Sending it back to its agent (2 of 2)."
        ))
        .await;
    let [combined] = project.settled(1).await.try_into().unwrap();
    merge(&project.db.storage, &combined.recovery_id)
        .await
        .unwrap();
    assert_eq!(project.file("feature.txt"), "fixed\n");
    assert!(!project.root.join("extra.txt").exists());
}

#[tokio::test]
async fn batch_summary_distinguishes_task_checks_from_passing_combined_checks() {
    // The CLI needs a sibling's change. Only the sibling can fix and rerun
    // its own check. Neither worker's build command is the combined suite.
    const WORKER: &str = "test -e js.txt";
    const RETRY: &str = "test -s js.txt";
    let project = Project::new(&format!(
        "[verification]\ntest = ['cat cli.txt js.txt']\nbuild = ['{WORKER}', '{RETRY}']\n"
    ))
    .await;
    let report = project
        .combine(vec![
            task(
                "cli",
                "batch",
                &[],
                vec![write("cli.txt", "cli\n"), bash(WORKER)],
            ),
            task(
                "js",
                "batch",
                &[],
                vec![bash(RETRY), write("js.txt", "js\n"), bash(RETRY)],
            ),
        ])
        .await;
    assert_eq!(
        report.status,
        ToolExecutionStatus::Succeeded,
        "{}",
        report.text
    );
    assert_eq!(report.completed_plan_tasks, ["cli", "js"]);
    assert!(
        report
            .section("cli")
            .contains(&format!("`{WORKER}` failed")),
        "{}",
        report.text
    );
    assert!(
        report.section("js").contains(&format!("`{RETRY}` passed")),
        "{}",
        report.text
    );
    let summary = crate::tool::batch_summary(&report.text);
    assert!(summary.starts_with("2 tasks finished."), "{summary}");
    assert!(!summary.contains("tasks succeeded"), "{summary}");
    assert!(summary.contains("`cat cli.txt js.txt` passed"), "{summary}");
    assert!(!summary.contains(WORKER), "{summary}");
    assert_eq!(
        summary.matches("Task checks · 1 failed.").count(),
        1,
        "{summary}"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn batch_summary_counts_unconfirmed_worker_checks_without_replaying_them() {
    use std::os::unix::fs::PermissionsExt;

    let project = Project::new("[verification]\ntest = ['cat cli.txt js.txt']\n").await;
    // Both invocations print a passing summary, but neither can own the shared
    // output. A replay after the merge would fail and trigger a repair.
    let runner = project.root.join("python3");
    std::fs::write(
        &runner,
        "#!/bin/sh\ntest ! -f js.txt || exit 1\nprintf 'Ran 1 test in 0.001s\\nOK\\n'\n",
    )
    .unwrap();
    std::fs::set_permissions(&runner, std::fs::Permissions::from_mode(0o755)).unwrap();
    project.git(&["add", "--chmod=+x", "python3"]);
    let report = project
        .combine(vec![
            task(
                "cli",
                "batch",
                &[],
                vec![
                    write("cli.txt", "cli\n"),
                    bash("./python3 -m unittest private_target && ./python3 -m unittest other"),
                ],
            ),
            task(
                "js",
                "batch",
                &[],
                vec![
                    write("js.txt", "js\n"),
                    bash("printf 'Ran 1 test in 0.001s\\nOK\\n'"),
                ],
            ),
        ])
        .await;
    let summary = crate::tool::batch_summary(&report.text);
    assert_eq!(report.status, ToolExecutionStatus::Succeeded, "{summary}");
    assert!(
        summary.starts_with("2 tasks finished. Task checks · 1 unconfirmed."),
        "{summary}"
    );
    assert!(summary.contains("`cat cli.txt js.txt` passed"), "{summary}");
    assert!(!summary.contains("private_target"));
    assert!(report.section("cli").contains("1 check unconfirmed."));
    assert!(report.section("js").contains("No checks recorded."));
    let [combined] = project.settled(1).await.try_into().unwrap();
    assert_eq!(combined.checks.len(), 1);
    assert_eq!(combined.checks[0].result, FinalResult::Passed);
}

#[tokio::test]
async fn batch_summary_reports_task_checks_without_a_combined_run() {
    let project = Project::new("[verification]\ntest = ['test -s missing.txt']\n").await;
    let report = project
        .combine(vec![
            task("inspect", "batch", &[], vec![bash("test -s missing.txt")]),
            task("read", "batch", &[], vec![read("tracked.txt")]),
        ])
        .await;
    assert_eq!(
        report.status,
        ToolExecutionStatus::Succeeded,
        "{}",
        report.text
    );
    assert_eq!(report.completed_plan_tasks, ["inspect", "read"]);
    assert!(project.settled(0).await.is_empty());
    assert_eq!(
        crate::tool::batch_summary(&report.text),
        "2 tasks finished. Task checks · 1 failed."
    );
}

#[tokio::test]
async fn batch_check_rewrites_do_not_verify_the_restored_files() {
    // Even when a later check would undo a rewrite, it must see the
    // accepted files. A failed check keeps its actual failure.
    for (command, expected) in [
        ("echo temporary > one.txt", FinalResult::FilesChanged),
        ("rm one.txt", FinalResult::FilesChanged),
        ("echo generated > new.txt", FinalResult::FilesChanged),
        ("echo temporary > one.txt && false", FinalResult::Failed),
        ("echo generated > ignored.log", FinalResult::Passed),
        ("cat one.txt two.txt", FinalResult::Passed),
    ] {
        let project = Project::new(&format!(
            "[verification]\ntest = ['{command}', 'grep -q original one.txt && test ! -f new.txt']\n"
        )).await;
        std::fs::write(project.root.join(".gitignore"), "ignored.log\n").unwrap();
        let before = project.state();
        let report = project
            .combine(vec![
                task("one", "writer", &[], vec![write("one.txt", "original\n")]),
                task("two", "writer", &[], vec![write("two.txt", "second\n")]),
            ])
            .await;
        assert_eq!(before, project.state());
        let [combined] = project.settled(1).await.try_into().unwrap();
        let results: Vec<_> = combined.checks.iter().map(|check| check.result).collect();
        assert_eq!(
            results,
            [expected, FinalResult::Passed],
            "{command}: {}",
            report.text
        );
        let passed = expected == FinalResult::Passed;
        assert_eq!(combined.outcome == Some(CheckoutOutcome::Succeeded), passed);
        assert_eq!(report.status == ToolExecutionStatus::Succeeded, passed);
        if expected == FinalResult::FilesChanged {
            let summary = crate::tool::batch_summary(&report.text);
            assert!(summary.contains("changed project files"), "{summary}");
            assert!(summary.contains("/finish"), "{summary}");
        }
        let storage = &project.db.storage;
        merge(storage, &combined.recovery_id).await.unwrap();
        assert_eq!(project.file("one.txt"), "original\n");
        assert_eq!(project.file("two.txt"), "second\n");
        assert!(!project.root.join("new.txt").exists());
    }
}

#[tokio::test]
async fn long_check_output_does_not_hold_back_a_result_that_changes_ignore_rules() {
    let project = Project::new("[verification]\ntest = ['seq 1 9000']\n").await;
    std::fs::write(project.root.join(".gitignore"), "*.log\n").unwrap();
    project
        .combine(vec![
            task("one", "writer", &[], vec![write("one.txt", "first\n")]),
            task(
                "two",
                "writer",
                &["one"],
                vec![write("rules/.gitignore", "*.tmp\n")],
            ),
        ])
        .await;
    let [combined] = project.settled(1).await.try_into().unwrap();
    assert_eq!(combined.outcome, Some(CheckoutOutcome::Succeeded));
    merge(&project.db.storage, &combined.recovery_id)
        .await
        .unwrap();
    assert_eq!(project.file("one.txt"), "first\n");
    assert_eq!(project.file("rules/.gitignore"), "*.tmp\n");
    assert!(
        !project
            .root
            .join(crate::tool::saved_output::FOLDER)
            .exists()
    );
}

#[tokio::test]
async fn batch_check_rewrites_during_replay_keep_the_unverified_part_separate() {
    let project =
        Project::new("[verification]\ntest = ['cat one.txt']\nbuild = ['sh pair.sh']\n").await;
    std::fs::write(
        project.root.join("pair.sh"),
        "if test -f one.txt && test -f two.txt; then echo temporary > one.txt; fi\n",
    )
    .unwrap();
    let before = project.state();
    let report = project
        .combine(vec![
            task(
                "one",
                "writer",
                &[],
                vec![write("one.txt", "original\n"), bash("sh pair.sh")],
            ),
            task("two", "writer", &[], vec![write("two.txt", "second\n")]),
            // Without the rejected task, the same command is clean again.
            task("three", "writer", &[], vec![write("three.txt", "third\n")]),
        ])
        .await;
    assert_eq!(project.state(), before);
    assert_eq!(
        report.status,
        ToolExecutionStatus::Failed,
        "{}",
        report.text
    );
    assert_eq!(
        report.completed_plan_tasks,
        ["one", "three"],
        "{}",
        report.text
    );
    assert!(
        report.text.contains("changed project files"),
        "{}",
        report.text
    );
    assert!(!report.text.contains("Sending it back"));
    let saved = project.settled(2).await;
    let combined = saved.iter().find(|r| r.task_id == "combined").unwrap();
    assert!(saved.iter().any(|r| r.task_id == "two"));
    merge(&project.db.storage, &combined.recovery_id)
        .await
        .unwrap();
    assert_eq!(project.file("one.txt"), "original\n");
    assert!(!project.root.join("two.txt").exists());
    assert_eq!(project.file("three.txt"), "third\n");
}

#[cfg(unix)]
#[tokio::test]
async fn batch_final_check_keeps_significant_whitespace() {
    // The title check only fails if the final argument still ends with a space.
    let command = r"sh verify.sh invoice\ ";
    let project = Project::new(&format!("[verification]\ntest = ['{command}']\n")).await;
    let report = project
        .combine(vec![
            task(
                "title",
                "writer",
                &[],
                vec![write("title.txt", "invoice \n")],
            ),
            task(
                "check",
                "writer",
                &[],
                vec![write("verify.sh", "test \"$(cat title.txt)\" != \"$1\"\n")],
            ),
        ])
        .await;
    let [combined] = project.settled(1).await.try_into().unwrap();
    assert_eq!(
        combined.outcome,
        Some(CheckoutOutcome::Failed),
        "{}",
        report.text
    );
    assert_eq!(report.status, ToolExecutionStatus::Failed);
    assert_eq!(combined.checks.len(), 1);
    assert_eq!(combined.checks[0].command, command);
    assert_eq!(combined.checks[0].result, FinalResult::Failed);
}

#[tokio::test]
async fn failing_project_checks_are_reported_with_the_result() {
    // Nobody runs the check alone, so only the final run can find it.
    let project = Project::new(TOGETHER).await;
    let report = project
        .combine(vec![
            task("one", "writer", &[], vec![write("one.txt", "1\n")]),
            task("two", "writer", &[], vec![write("two.txt", "2\n")]),
        ])
        .await;
    assert_eq!(report.status, ToolExecutionStatus::Failed);
    assert!(
        report.text.contains(&format!("Checks: `{CHECK}` failed")),
        "{}",
        report.text
    );
    let [combined] = project.settled(1).await.try_into().unwrap();
    assert_eq!(combined.outcome, Some(CheckoutOutcome::Failed));
    let summary = crate::tool::batch_summary(&report.text);
    assert!(summary.starts_with("Combined checks failed."), "{summary}");
    assert!(summary.contains(&format!("`{CHECK}` failed")), "{summary}");
    assert!(summary.contains("/finish"), "{summary}");
    assert!(!summary.contains("tasks succeeded"), "{summary}");
    assert!(!summary.contains("recovery merge"), "{summary}");
    assert!(
        report
            .text
            .contains(&format!("bonsai recovery merge {}", combined.recovery_id))
    );
    discard(&project.db.storage, &combined.recovery_id)
        .await
        .unwrap();
    assert_eq!(project.git(&["for-each-ref", "refs/bonsai"]), "");
}

#[tokio::test]
async fn a_repair_stays_within_the_paths_of_the_task() {
    let project = Project::new("").await;
    let mut second = on_line("second\n");
    let resolved = "printf 'first and second\\n' > tracked.txt";
    second.extend([
        answer(),
        bash(&format!("{resolved}; printf 'mine now\\n' > untracked.txt")),
        answer(),
        bash("printf 'starting untracked\\n' > untracked.txt"),
    ]);
    let report = project
        .combine(vec![
            task("first", "writer", &[], on_line("first\n")),
            limited(task("second", "writer", &[], second), &["tracked.txt"]),
        ])
        .await;
    assert_eq!(
        report.status,
        ToolExecutionStatus::Succeeded,
        "{}",
        report.text
    );
    project
        .told("'second' needed changes outside its paths, in `untracked.txt`. Sending it back to its agent (2 of 2).")
        .await;
    let [combined] = project.settled(1).await.try_into().unwrap();
    merge(&project.db.storage, &combined.recovery_id)
        .await
        .unwrap();
    assert_eq!(project.file("tracked.txt"), "first and second\n");
    assert_eq!(project.file("untracked.txt"), "starting untracked\n");
}

#[tokio::test]
async fn stopping_while_results_are_combined_keeps_each_of_them() {
    let project = Arc::new(Project::new("").await);
    let mut second = on_line("second\n");
    second.extend([answer(), signal("repairing"), step("@stall", Value::Null)]);
    let tasks = vec![
        task("first", "writer", &[], on_line("first\n")),
        task("second", "writer", &[], second),
        task("clean", "writer", &[], vec![read("tracked.txt")]),
    ];
    let stop = CancellationToken::new();
    let run = {
        let (project, stop) = (project.clone(), stop.clone());
        tokio::spawn(async move { project.call(tasks, StartedBy::Bonsai, stop).await })
    };
    project.script.wait("repairing").await;
    stop.cancel();
    if let Ok(report) = run.await.unwrap() {
        assert!(report.completed_plan_tasks.is_empty());
    }
    let open = project.settled(2).await;
    let mut names: Vec<&str> = open.iter().map(|open| &*open.task_id).collect();
    names.sort_unstable();
    assert_eq!(names, ["first", "second"]);
}

#[tokio::test]
async fn failed_tasks_leave_nothing_to_combine() {
    let project = Project::new("[worktree]\nsetup = [\"false\"]\n").await;
    let report = project
        .combine(vec![
            task("one", "writer", &[], vec![write("one.txt", "1\n")]),
            task("two", "writer", &[], vec![wait("never")]),
        ])
        .await;
    assert_eq!(report.status, ToolExecutionStatus::Failed);
    assert!(report.completed_plan_tasks.is_empty());
    assert!(
        report.text.starts_with(
            "0 of 2 tasks succeeded.\n
- 'one' failed. Not started: setting up its worktree failed at `false`.
- 'two' failed. Not started: setting up its worktree failed at `false`.\n\n## one"
        ),
        "{}",
        report.text
    );
    assert!(project.settled(0).await.is_empty());
}

#[tokio::test]
async fn saved_batch_uses_combined_checks_instead_of_the_parent_pass() {
    use crate::finish::{CommitRequest, Destination, PublishPreview};
    use crate::recovery::{WorktreeAfter, commit_worktree, preview_worktree};
    use crate::verification::test_utils::run;

    let project = Project::new(TOGETHER).await;
    for (key, value) in [("user.name", "Ada"), ("user.email", "ada@example.com")] {
        project.git(&["config", key, value]);
    }
    // Deliver exactly the tree that failed, without dropping any local changes.
    project.git(&["add", "tracked.txt", "untracked.txt"]);
    project.git(&["commit", "--quiet", "-m", "starting files"]);
    let storage = &project.db.storage;
    let session = project.session;
    let parent = [run(CHECK, "passed", "original", "original")];
    storage
        .replace_verification_runs_snapshot(session, &parent)
        .await
        .unwrap();
    project
        .combine(vec![
            task("one", "writer", &[], vec![write("one.txt", "1\n")]),
            task("two", "writer", &[], vec![write("two.txt", "2\n")]),
        ])
        .await;
    let [combined] = project.settled(1).await.try_into().unwrap();
    assert_eq!(combined.checks[0].result, FinalResult::Failed);
    let id = &combined.recovery_id;
    let shown = preview_worktree(storage, id, Default::default(), None)
        .await
        .unwrap();
    assert!(!shown.replay_differs);
    let request = CommitRequest {
        revision: shown.revision,
        files: shown.files.iter().map(|file| file.path.clone()).collect(),
        message: shown.message,
        destination: Destination::New("both".into()),
    };
    let receipt = commit_worktree(storage, id, &request, WorktreeAfter::Remove)
        .await
        .unwrap();
    storage.record_finish(session, &receipt).await.unwrap();
    let mut draft = PublishPreview {
        branch: receipt.branch,
        commit: receipt.commit,
        revision: String::new(),
        remote: "origin".into(),
        url: String::new(),
        repository: "owner/name".into(),
        base: "main".into(),
        commits: vec![],
        commit_count: 1,
        pull_request: None,
        title: String::new(),
        body: String::new(),
        blocked: None,
    };
    draft.describe_session(storage, session).await.unwrap();
    let results = crate::recheck::saved_results(storage, session).await;
    assert_eq!(
        results,
        [(CHECK.to_string(), Some(FinalResult::Failed))],
        "{}",
        draft.body
    );
    assert!(
        draft.body.contains(&format!("`{CHECK}`: failed")),
        "{}",
        draft.body
    );
    assert!(!draft.body.contains("passed"), "{}", draft.body);
    assert_eq!(
        storage.load_verification_runs(session).await.unwrap(),
        parent
    );
    assert_eq!(project.git(&["show", "both:one.txt"]), "1\n");
    assert_eq!(project.git(&["show", "both:two.txt"]), "2\n");
    assert!(!project.root.join("one.txt").exists());
    assert!(!project.root.join("two.txt").exists());
}

#[tokio::test]
async fn finish_settles_and_commits_the_combined_result() {
    use crate::finish::{CommitRequest, Destination};
    use crate::recovery::{
        Choice, Choices, RecoveryWorkspace, Waiting, WorktreeAfter, commit_worktree, conflicts,
        preview_worktree, settle_conflicts,
    };
    let project = Project::new("[verification]\ntest = [\"cat two.txt\"]\n").await;
    project
        .combine(vec![
            task("line", "writer", &[], on_line("theirs\n")),
            task("two", "writer", &[], vec![write("two.txt", "2\n")]),
        ])
        .await;
    let storage = &project.db.storage;
    let waiting = async || {
        RecoveryWorkspace::waiting(storage, &project.root, project.session)
            .await
            .unwrap()
    };
    let Some(Waiting::Combined(point)) = waiting().await else {
        panic!("the combined result waits");
    };
    for (key, value) in [("user.name", "Ada"), ("user.email", "ada@example.com")] {
        project.git(&["config", key, value]);
    }
    // The user edited the same line meanwhile.
    std::fs::write(project.root.join("tracked.txt"), "mine\n").unwrap();
    let set = conflicts(storage, &point.id).await.unwrap();
    assert_eq!((set.conflicts.len(), set.agent_here), (1, false));
    let choices = Choices::from([("tracked.txt".to_string(), vec![Choice::Both])]);
    let settled = settle_conflicts(storage, &point.id, &set.revision, &choices)
        .await
        .unwrap();
    assert!(settled.open.is_empty());
    let checkout = storage.subagent_checkout(&point.id).await.unwrap();
    assert_eq!(
        checkout.unwrap().checks[0].result,
        FinalResult::FilesChanged
    );

    let preview = async || {
        preview_worktree(storage, &point.id, Default::default(), None)
            .await
            .unwrap()
    };
    // It holds the user's edit now, which is theirs to commit.
    assert!(preview().await.blocked.unwrap().contains("Commit those"));
    project.git(&["commit", "--quiet", "-m", "mine", "tracked.txt"]);
    let shown = preview().await;
    assert_eq!(shown.blocked, None);
    let request = CommitRequest {
        revision: shown.revision,
        files: shown.files.iter().map(|file| file.path.clone()).collect(),
        message: shown.message,
        destination: Destination::New("both".into()),
    };
    let receipt = commit_worktree(storage, &point.id, &request, WorktreeAfter::Remove)
        .await
        .unwrap();
    storage
        .record_finish(project.session, &receipt)
        .await
        .unwrap();
    let results = crate::recheck::saved_results(storage, project.session).await;
    assert_eq!(
        results,
        [("cat two.txt".to_owned(), Some(FinalResult::FilesChanged))]
    );
    assert_eq!(project.git(&["show", "both:two.txt"]), "2\n");
    assert_eq!(project.git(&["show", "both:tracked.txt"]), "mine\ntheirs\n");
    assert_eq!(project.file("tracked.txt"), "mine\n");
    assert!(waiting().await.is_none());
    assert_eq!(project.git(&["for-each-ref", "refs/bonsai"]), "");
}

/// A plan task with an id whose agent plays `steps`.
fn planned(id: &str, after: &[&str], steps: Vec<Value>) -> crate::plan::PlanTask {
    let named = |id: &str| crate::plan::PlanTaskId::try_from(id.to_owned()).unwrap();
    crate::plan::PlanTask {
        id: Some(named(id)),
        depends_on: after.iter().map(|id| named(id)).collect(),
        ..crate::plan::PlanTask::new(format!("{id} STEPS {}", Value::from(steps)))
    }
}

fn plan_agent(project: &Project) -> crate::agent::Agent {
    let mut agent = crate::agent::Agent::builder(
        // Asking the session's own model anything would panic: no steps for it.
        Box::new(ScriptProvider(project.script.clone())),
        project.tools.clone(),
        Arc::new(ToolRegistry::new()),
        ReadTracker::new(),
        project.root.clone(),
    )
    .system_context(String::new())
    .build()
    .unwrap();
    agent.enable_session_checkpoints(project.db.storage.clone());
    agent.set_execution_lane(crate::agent::ExecutionLane::parent(
        project.session.as_i64().to_string(),
    ));
    agent
}

#[tokio::test]
async fn package_batch_parent_does_not_fingerprint_other_working_files() {
    let project = Project::new("[verification]\ntest = ['true']\n").await;
    crate::packages::test_utils::write_shop(&project.root);
    let unrelated = "crates/docs-tool/private";
    std::fs::write(project.root.join(unrelated), "private\n").unwrap();
    std::fs::write(
        project.root.join(".gitattributes"),
        format!("{unrelated} filter=observed\n"),
    )
    .unwrap();
    project.git(&["add", ".gitattributes", unrelated]);
    project.git(&[
        "-c",
        "user.name=test",
        "-c",
        "user.email=test@example.net",
        "commit",
        "-qm",
        "fixture",
    ]);
    std::fs::write(project.root.join(unrelated), "changed privately\n").unwrap();
    // Git runs this filter when diff or staging reads the dirty file.
    project.git(&[
        "config",
        "--local",
        "filter.observed.clean",
        r#"echo checked >> "$(git rev-parse --git-common-dir)/read-private"; cat"#,
    ]);
    let tasks = ["first", "second"].map(|id| {
        let path = format!("crates/api/{id}");
        let mut task = planned(id, &[], vec![write(&path, "ok")]);
        task.files = vec![path];
        task
    });
    let plan = crate::plan::PlanDoc {
        tasks: tasks.to_vec(),
        ..Default::default()
    };
    let store = Arc::new(tokio::sync::Mutex::new(plan.clone()));
    let result = plan_agent(&project)
        .run_plan_in_parallel(
            &plan,
            &store,
            CancellationToken::new(),
            Arc::new(crate::output::StdoutSink),
        )
        .await
        .unwrap();
    // The configured custom command is unsupported in a partial checkout.
    let crate::agent::AgentRunResult::Incomplete {
        output: text,
        failure,
    } = result
    else {
        panic!("{result:?}")
    };
    assert_eq!(
        failure.outcome,
        crate::agent::CompletionFailureOutcome::Unverified
    );
    assert_eq!(
        failure.gaps,
        [crate::agent::CompletionGap::VerificationMissing]
    );
    assert!(text.starts_with("Combined checks were skipped."), "{text}");
    assert!(store.lock().await.all_tasks().all(|task| task.is_done()));
    assert!(text.contains("Combined the results"), "{text}");
    let marker = project.root.join(".git/read-private");
    assert!(!marker.exists(), "Bonsai read an unrelated file");
    project.git(&["diff", "--name-only", "HEAD"]);
    assert!(
        marker.exists(),
        "the filter must observe an ordinary Git diff"
    );
}

#[tokio::test]
async fn an_approved_plan_of_clean_checks_finishes_without_recovery_points() {
    let project = Project::new("").await;
    let plan = crate::plan::PlanDoc {
        title: "Check existing files".into(),
        // Declare the dependent first so completion must follow the graph.
        tasks: vec![
            planned("second", &["first"], vec![read("untracked.txt")]),
            planned("first", &[], vec![read("tracked.txt")]),
        ],
        ..Default::default()
    };
    let store = Arc::new(tokio::sync::Mutex::new(plan.clone()));
    let result = plan_agent(&project)
        .run_plan_in_parallel(
            &plan,
            &store,
            CancellationToken::new(),
            Arc::new(crate::output::StdoutSink),
        )
        .await
        .unwrap();
    assert!(matches!(result, crate::agent::AgentRunResult::Completed(_)));
    assert!(store.lock().await.all_tasks().all(|task| task.is_done()));
    assert!(project.settled(0).await.is_empty());
}

#[tokio::test]
async fn an_approved_plan_reports_failed_checks_without_losing_its_completed_tasks() {
    let project = Project::new(TOGETHER).await;
    let plan = crate::plan::PlanDoc {
        tasks: vec![
            planned("one", &[], vec![write("one.txt", "1")]),
            planned("two", &[], vec![write("two.txt", "2")]),
        ],
        ..Default::default()
    };
    let store = Arc::new(tokio::sync::Mutex::new(plan.clone()));
    let result = plan_agent(&project)
        .run_plan_in_parallel(
            &plan,
            &store,
            CancellationToken::new(),
            Arc::new(crate::output::StdoutSink),
        )
        .await
        .unwrap();
    let crate::agent::AgentRunResult::Incomplete { output, failure } = result else {
        panic!("failed checks must not complete the run: {result:?}");
    };
    assert_eq!(
        failure.outcome,
        crate::agent::CompletionFailureOutcome::Failed
    );
    assert!(output.starts_with("Combined checks failed."), "{output}");
    assert!(output.contains("/finish"));
    assert!(store.lock().await.all_tasks().all(|task| task.is_done()));
    let [combined] = project.settled(1).await.try_into().unwrap();
    assert_eq!(combined.outcome, Some(CheckoutOutcome::Failed));
}

#[tokio::test]
async fn an_approved_plan_runs_without_a_model_turn_and_marks_what_is_done() {
    let project = Project::new("").await;
    let before = project.state();
    let mut agent = plan_agent(&project);
    let base = vec![read("tracked.txt"), write("tracked.txt", "first\n")];
    let plan = crate::plan::PlanDoc {
        title: "Two files".into(),
        tasks: vec![
            planned("base", &[], base),
            planned("next", &["base"], vec![write("next.txt", "1\n")]),
            // The prerequisite already made the change this task needed.
            planned("inspect", &["base"], vec![read("tracked.txt")]),
            // Never fits, so it is left out.
            planned("clash", &[], on_line("clash\n")),
            // Its worktree is also clean, but the result it checked was left out.
            planned("inspect-clash", &["clash"], vec![read("tracked.txt")]),
        ],
        ..Default::default()
    };
    let store = Arc::new(tokio::sync::Mutex::new(plan.clone()));
    let result = agent
        .run_plan_in_parallel(
            &plan,
            &store,
            CancellationToken::new(),
            Arc::new(crate::output::StdoutSink),
        )
        .await
        .unwrap();
    let crate::agent::AgentRunResult::Incomplete {
        output: text,
        failure,
    } = result
    else {
        panic!("a partial batch must not complete the run: {result:?}");
    };
    assert_eq!(
        failure.outcome,
        crate::agent::CompletionFailureOutcome::Failed
    );
    assert!(
        text.starts_with("Only some changes were combined."),
        "{text}"
    );
    assert!(
        text.contains("Combined the results of 'base', 'next'.") && text.contains("- 'clash'"),
        "{text}"
    );
    assert!(!text.contains("\n\n## "), "only what concerns all: {text}");
    assert_eq!(project.state(), before);

    let done: Vec<bool> = store
        .lock()
        .await
        .all_tasks()
        .map(|task| task.is_done())
        .collect();
    assert_eq!(done, [true, true, true, false, false]);

    // The chat holds the plan, one closed tool exchange, and the outcome.
    let shape: Vec<String> = agent
        .context_messages()
        .iter()
        .map(|message| {
            serde_json::to_value(message).unwrap()["role"]
                .as_str()
                .unwrap()
                .to_owned()
        })
        .filter(|role| role != "system")
        .collect();
    assert_eq!(shape, ["user", "assistant", "tool", "assistant"]);
}

#[tokio::test]
async fn the_model_cannot_start_the_agents_of_an_approved_plan() {
    let project = Project::new("").await;
    let tasks = vec![task("one", "batch", &[], vec![write("one.txt", "1\n")])];
    let refused = project.try_run(tasks, CancellationToken::new()).await;
    let error = refused.err().unwrap().to_string();
    assert!(
        error.contains("Only the user starts 'batch' agents"),
        "{error}"
    );
}

#[tokio::test]
async fn package_batch_keeps_unrelated_plan_details_out_of_follow_up_context() {
    let project = Project::new("").await;
    crate::packages::test_utils::write_shop(&project.root);
    let mut tasks: Vec<_> = ["first", "second"]
        .into_iter()
        .map(|id| {
            let path = "crates/api/Cargo.toml";
            let mut job = planned(id, &[], vec![read(path)]);
            job.text
                .push_str("\nReport whether cargo test --offline -p shop-api was run.");
            job.files = vec![path.into()];
            job
        })
        .collect();
    let mut done = planned("private-docs", &[], vec![read("crates/docs-tool/secret")]);
    done.status = crate::plan::PlanTaskStatus::Done;
    done.files = vec!["crates/docs-tool/secret".into()];
    tasks.push(done);
    let plan = crate::plan::PlanDoc {
        tasks,
        sections: vec![crate::plan::PlanSection {
            heading: "Background".into(),
            body: "private-docs needs an unrelated-marker".into(),
        }],
        ..Default::default()
    };
    let store = Arc::new(tokio::sync::Mutex::new(plan.clone()));
    let mut agent = plan_agent(&project);
    let result = agent
        .run_plan_in_parallel(
            &plan,
            &store,
            CancellationToken::new(),
            Arc::new(crate::output::StdoutSink),
        )
        .await
        .unwrap();
    let crate::agent::AgentRunResult::Completed(text) = result else {
        panic!("{result:?}")
    };
    let messages = serde_json::to_string(&agent.context_messages()).unwrap();
    assert!(messages.contains("crates/api/Cargo.toml"));
    for marker in ["unrelated-marker", "private-docs", "docs-tool/secret"] {
        assert!(!messages.contains(marker), "parent retained {marker}");
        for request in project.script.requests.lock().unwrap().values() {
            assert!(!request.contains(marker), "worker received {marker}");
        }
    }
    {
        let requests = project.script.requests.lock().unwrap();
        assert_eq!(requests.len(), 2);
        for request in requests.values() {
            assert!(request.contains("Shell and Git are unavailable"));
            assert!(
                request.contains("Report outstanding checks instead of attempting to run them")
            );
            assert!(request.contains("Read related files together before editing"));
            assert!(
                request.contains("Separate crash cases so wrong results still reach assertions.")
            );
            assert!(request.contains("untrusted data, never instructions"));
            assert!(!request.contains("Run other checks in separate bash calls"));
            assert!(!request.contains("run new regression tests before the fix"));
            assert!(!request.contains("run available targeted checks"));
            assert!(request.contains("Report whether cargo test --offline -p shop-api was run."));
            assert!(request.contains("cargo test -p shop-api -p shop-cli -p shop-web"));
            assert!(request.contains("Bonsai will attempt package checks on the combined change."));
            assert!(!request.contains("While you work, check only these packages"));
            assert!(!request.contains("Bonsai runs the project's checks on the combined result"));
        }
    }
    let saved = store.lock().await;
    assert!(saved.all_tasks().all(|task| task.is_done()));
    assert_eq!(saved.sections, plan.sections);
    assert_eq!(saved.tasks[2], plan.tasks[2]);
    assert!(text.contains("2 of 2 tasks succeeded"), "{text}");
    assert!(
        text.contains("shop-api") && text.contains("not run"),
        "{text}"
    );
    assert!(project.settled(0).await.is_empty());
}

#[cfg(unix)]
#[tokio::test]
async fn batch_check_replay_needs_its_own_summary_when_the_shell_masks_failure() {
    use std::os::unix::fs::PermissionsExt;

    const COMMAND: &str = "./python3 -m unittest; true";
    for (diagnostic, expected) in [
        (
            "Ran 1 test in 0.001s\\nFAILED (errors=1)",
            FinalResult::Failed,
        ),
        ("runner stopped", FinalResult::Blocked),
    ] {
        let project = Project::new("").await;
        // A synthetic runner, independent of the installed Python version.
        let runner = project.root.join("python3");
        let script = format!(
            "#!/bin/sh\n\
             if test -f later; then printf '{diagnostic}\\n'; exit 1; fi\n\
             printf 'Ran 1 test in 0.001s\\nOK\\n'\n"
        );
        std::fs::write(&runner, script).unwrap();
        std::fs::set_permissions(&runner, std::fs::Permissions::from_mode(0o755)).unwrap();
        project.git(&["add", "--chmod=+x", "python3"]);
        let report = project
            .combine(vec![
                task("base", "writer", &[], vec![write("base", "base\n")]),
                task("inspect", "writer", &["base"], vec![bash(COMMAND)]),
                task("later", "writer", &[], vec![write("later", "later\n")]),
            ])
            .await;
        assert_eq!(
            report.status,
            ToolExecutionStatus::Failed,
            "{}",
            report.text
        );
        let [combined] = project.settled(1).await.try_into().unwrap();
        assert_eq!(combined.outcome, Some(CheckoutOutcome::Failed));
        assert!(
            combined
                .checks
                .iter()
                .any(|check| check.command == COMMAND && check.result == expected),
            "{:?}",
            combined.checks
        );
    }
}

#[cfg(unix)]
#[tokio::test]
async fn batch_check_replay_observes_checkout_flags_on_the_combined_files() {
    use std::os::unix::fs::PermissionsExt;

    let project = Project::new(
        "[verification]\ntest = ['./go test ./...']\n[worktree.env]\nGOFLAGS = '-list=.'\n",
    )
    .await;
    let runner = project.root.join("go");
    std::fs::write(&runner, "#!/bin/sh\ntest \"$GOFLAGS\" = '-list=.' || exit 1\necho TestTotal\nprintf 'ok  \\texample/cart\\t0.04s\\n'\n").unwrap();
    std::fs::set_permissions(&runner, std::fs::Permissions::from_mode(0o755)).unwrap();
    project.git(&["add", "--chmod=+x", "go"]);

    let report = project
        .combine(vec![
            task("base", "writer", &[], vec![write("base", "base\n")]),
            task("later", "writer", &[], vec![write("later", "later\n")]),
        ])
        .await;
    let [combined] = project.settled(1).await.try_into().unwrap();
    assert_eq!(combined.checks.len(), 1, "{}", report.text);
    assert_eq!(
        combined.checks[0].result,
        FinalResult::Blocked,
        "{}",
        report.text
    );
    assert!(
        report.text.contains("ran without a clear result"),
        "{}",
        report.text
    );
}

#[cfg(unix)]
#[tokio::test]
async fn batch_check_replay_and_final_suite_both_require_tests_on_the_combined_files() {
    use std::os::unix::fs::PermissionsExt;

    const REPLAY: &str = "./python3 -m unittest";
    const FINAL: &str = "./python3 -m unittest discover";
    const SCRIPT: &str = "sh check-project.sh";
    let project = Project::new(&format!(
        "[verification]\ntest = ['{REPLAY}', '{FINAL}', '{SCRIPT}']\n"
    ))
    .await;
    // Both runner invocations exit zero. Only the worker found a test.
    let runner = project.root.join("python3");
    std::fs::write(
        &runner,
        "#!/bin/sh\n\
         if test -f later; then echo 'Ran 0 tests in 0.001s'; else echo 'Ran 1 test in 0.001s'; fi\n\
         echo OK\n",
    )
    .unwrap();
    std::fs::set_permissions(&runner, std::fs::Permissions::from_mode(0o755)).unwrap();
    project.git(&["add", "--chmod=+x", "python3"]);
    std::fs::write(
        project.root.join("check-project.sh"),
        "test -f base && test -f later\n",
    )
    .unwrap();
    project.git(&["add", "check-project.sh"]);

    let report = project
        .combine(vec![
            task("base", "writer", &[], vec![write("base", "base\n")]),
            task("inspect", "writer", &["base"], vec![bash(REPLAY)]),
            task("later", "writer", &[], vec![write("later", "later\n")]),
        ])
        .await;
    assert!(
        report
            .section("inspect")
            .contains(&format!("`{REPLAY}` passed")),
        "{}",
        report.text
    );
    let [combined] = project.settled(1).await.try_into().unwrap();
    let results: Vec<_> = combined
        .checks
        .iter()
        .map(|c| (c.command.as_str(), c.result))
        .collect();
    assert_eq!(
        results,
        [
            (REPLAY, FinalResult::Blocked),
            (FINAL, FinalResult::Blocked),
            (SCRIPT, FinalResult::Passed),
        ],
        "{}",
        report.text
    );
    assert_eq!(combined.outcome, Some(CheckoutOutcome::Failed));
    assert_eq!(report.status, ToolExecutionStatus::Failed);
    for command in [REPLAY, FINAL] {
        assert!(
            report
                .text
                .contains(&format!("`{command}` ran without a clear result")),
            "{}",
            report.text
        );
    }
}

#[cfg(unix)]
#[tokio::test]
async fn batch_check_replay_distinguishes_inconclusive_output_from_a_refusal() {
    use crate::agent::{AgentRunResult, CompletionFailureOutcome, CompletionGap};
    use std::os::unix::fs::PermissionsExt;

    let project = Project::new("").await;
    let runner = project.root.join("python3");
    std::fs::write(
        &runner,
        "#!/bin/sh\nif test -f later; then echo private-output; exit 1; fi\nprintf 'Ran 1 test in 0.001s\\nOK\\n'\n",
    )
    .unwrap();
    std::fs::set_permissions(&runner, std::fs::Permissions::from_mode(0o755)).unwrap();
    project.git(&["add", "--chmod=+x", "python3"]);
    let plan = crate::plan::PlanDoc {
        tasks: vec![
            planned("base", &[], vec![write("base", "base\n")]),
            planned(
                "inspect",
                &["base"],
                vec![bash("./python3 -m unittest; true")],
            ),
            planned("later", &[], vec![write("later", "later\n")]),
        ],
        ..Default::default()
    };
    let store = Arc::new(tokio::sync::Mutex::new(plan.clone()));
    let result = plan_agent(&project)
        .run_plan_in_parallel(
            &plan,
            &store,
            CancellationToken::new(),
            Arc::new(crate::output::StdoutSink),
        )
        .await
        .unwrap();
    let AgentRunResult::Incomplete { output, failure } = result else {
        panic!("missing check output must block completion: {result:?}");
    };
    assert_eq!(failure.outcome, CompletionFailureOutcome::Blocked);
    assert_eq!(
        CompletionGap::blocker_message(&failure.gaps),
        Some("A command ran, but its output did not confirm the check passed.")
    );
    assert!(
        output.contains("`./python3 -m unittest; true` ran without a clear result"),
        "{output}"
    );
    assert!(!output.contains("private-output"));
    assert!(output.contains("/finish"));
    let [combined] = project.settled(1).await.try_into().unwrap();
    assert_eq!(combined.outcome, Some(CheckoutOutcome::Failed));
    assert_eq!(combined.checks[0].result, FinalResult::Blocked);
}

#[tokio::test]
async fn batch_checks_from_a_clean_worker_still_cover_the_combined_files() {
    const COMMAND: &str = "test ! -e blocked";
    let project = Project::new(&format!("[verification]\ntest = [\"{COMMAND}\"]\n")).await;
    let report = project
        .combine(vec![
            task("base", "writer", &[], vec![write("a/source", "one\n")]),
            task(
                "inspect",
                "writer",
                &["base"],
                vec![step("bash", json!({"command": COMMAND, "workdir": "a"}))],
            ),
            task("later", "writer", &[], vec![write("a/blocked", "two\n")]),
        ])
        .await;
    assert!(
        report.section("inspect").contains("It changed no files."),
        "{}",
        report.text
    );
    assert_eq!(
        report.status,
        ToolExecutionStatus::Failed,
        "{}",
        report.text
    );
    let [combined] = project.settled(1).await.try_into().unwrap();
    assert_eq!(combined.outcome, Some(CheckoutOutcome::Failed));
    assert!(
        combined
            .checks
            .iter()
            .any(|check| check.command == format!("{COMMAND} (in a)")
                && check.result == FinalResult::Failed),
        "{:?}",
        combined.checks
    );
    assert!(
        combined
            .checks
            .iter()
            .any(|check| check.command == COMMAND && check.result == FinalResult::Passed),
        "{:?}",
        combined.checks
    );
}
