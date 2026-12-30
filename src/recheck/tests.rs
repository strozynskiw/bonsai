use super::*;
use crate::storage::test_utils::TestStorage;
use crate::verification::one_line;
use crate::verification::test_utils::run;

const CHECKS: &str =
    "[verification]\ntest = [\"sh test.sh\", \"sh leak.sh\"]\nbuild = [\"sh build.sh\"]\n";

/// A trusted project with a session that delivered one commit on `feat/x`.
struct Fixture {
    storage: TestStorage,
    id: SessionId,
    project_id: i64,
}

impl Fixture {
    async fn new() -> Self {
        let storage = TestStorage::new().await;
        let id = storage.start_session().await;
        let project_id = storage
            .storage
            .ensure_project(storage.project_path())
            .await
            .unwrap();
        let fixture = Self {
            storage,
            id,
            project_id,
        };
        fixture.trust(WorkspaceTrust::Trusted).await;
        fixture.git(&["init", "--quiet", "--initial-branch=main"]);
        // The database of the test lies in the same folder.
        fixture.write(".gitignore", "bonsai.db*\nrechecks/\nlocal.txt\n");
        fixture.write(".bonsai/config.toml", CHECKS);
        fixture.write("test.sh", "test -f present.txt && test ! -e local.txt\n");
        fixture.write("build.sh", "grep -q x x.txt\n");
        fixture.write(
            "leak.sh",
            "echo key sk-ant-api03-abcdefghijklmnopqrstuvwxyz0123456789; exit 3\n",
        );
        fixture.write("present.txt", "");
        fixture.commit("base");
        fixture.git(&["switch", "--quiet", "-c", "feat/x"]);
        fixture.write("x.txt", "x\ny\n");
        fixture.deliver().await;
        fixture
    }

    fn root(&self) -> &Path {
        self.storage.project_path()
    }

    async fn trust(&self, trust: WorkspaceTrust) {
        WorkspaceTrustGate::load(self.storage.storage.clone(), self.project_id)
            .await
            .unwrap()
            .set_state(trust)
            .await
            .unwrap();
    }

    fn write(&self, path: &str, text: &str) {
        let path = self.root().join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    fn git(&self, args: &[&str]) -> String {
        let output = std::process::Command::new("git")
            .arg("-C")
            .arg(self.root())
            .args(["-c", "user.name=Ada", "-c", "user.email=ada@example.com"])
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "git {args:?}: {output:?}");
        String::from_utf8(output.stdout).unwrap().trim().to_string()
    }

    fn commit(&self, subject: &str) -> String {
        self.git(&["add", "--all"]);
        self.git(&["commit", "--quiet", "-m", subject]);
        self.git(&["rev-parse", "HEAD"])
    }

    async fn deliver(&self) -> String {
        let commit = self.commit("add x");
        self.storage
            .storage
            .record_session_commit(self.id, "feat/x", &commit)
            .await
            .unwrap();
        commit
    }

    async fn delivery(&self) -> Delivery {
        Delivery::load(self.storage.storage.clone(), self.root(), None)
            .await
            .unwrap()
    }

    async fn rerun(&self, chosen: &[&str]) -> Report {
        let delivery = self.delivery().await;
        let mut report = delivery.report().await.unwrap();
        let chosen: Vec<String> = chosen.iter().map(ToString::to_string).collect();
        let copy = delivery.copy().await.unwrap();
        delivery
            .rerun(&mut report, &chosen, &copy, CommandSandbox::disabled())
            .await
            .unwrap();
        report
    }
}

fn outcome(report: &Report, command: &str) -> Option<CheckOutcome> {
    let check = report
        .checks
        .iter()
        .find(|check| check.command == command)
        .unwrap();
    check.clean_copy.as_ref().map(|clean| clean.outcome)
}

#[cfg(unix)]
#[tokio::test]
async fn recheck_keeps_the_exact_checkout_path() {
    let fixture = Fixture::new().await;
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().canonicalize().unwrap().join("task\n ");
    fixture.git(&[
        "worktree",
        "add",
        "--detach",
        repo.to_str().unwrap(),
        "HEAD",
    ]);
    let storage = fixture.storage.storage.clone();
    let session = storage
        .start_session(&repo, "mock", "test", Default::default())
        .await
        .unwrap();
    let commit = fixture.git(&["rev-parse", "HEAD"]);
    storage
        .record_session_commit(session, "feat/x", &commit)
        .await
        .unwrap();
    let delivery = Delivery::load(storage, &repo, Some(session)).await.unwrap();
    assert_eq!(delivery.repository, repo);
    assert_eq!(delivery.branch.commit, commit);
}

#[tokio::test]
async fn a_change_is_checked_where_only_its_commit_exists() {
    let fixture = Fixture::new().await;
    // Nothing outside the commit reaches the copy: not an ignored file, and
    // not a later edit.
    fixture.write("local.txt", "");
    fixture.write("x.txt", "edited later\n");
    let hook = fixture.root().join(".git/hooks/post-checkout");
    crate::util::git::write_test_script(&hook, "#!/bin/sh\ntouch hook-ran\n");

    let report = fixture.rerun(&["sh test.sh", "sh build.sh"]).await;
    assert_eq!(outcome(&report, "sh test.sh"), Some(CheckOutcome::Passed));
    assert_eq!(outcome(&report, "sh build.sh"), Some(CheckOutcome::Passed));
    assert_eq!(outcome(&report, "sh leak.sh"), None);
    assert_eq!(report.base, fixture.git(&["rev-parse", "main"]));
    assert_eq!(
        report.files,
        [ChangedFile {
            path: "x.txt".into(),
            added: Some(2),
            removed: Some(0),
        }]
    );
    let rechecks = fixture.root().join("rechecks");
    assert_eq!(std::fs::read_dir(rechecks).unwrap().count(), 0);
    assert_eq!(fixture.git(&["status", "--porcelain"]), "M x.txt");
    assert!(!fixture.root().join("hook-ran").exists());

    // Another run adds to the results instead of replacing them.
    fixture.rerun(&["sh leak.sh"]).await;
    let report = fixture.delivery().await.report().await.unwrap();
    assert_eq!(outcome(&report, "sh test.sh"), Some(CheckOutcome::Passed));
    assert_eq!(outcome(&report, "sh leak.sh"), Some(CheckOutcome::Failed));
}

#[tokio::test]
async fn recheck_runs_the_configured_shell_commands_verbatim() {
    let fixture = Fixture::new().await;
    // Both commands pass if their whitespace is collapsed to single spaces.
    fixture.write(
        ".bonsai/config.toml",
        r#"[verification]
test = ["test 'a  b' = 'a b'", "true\nfalse"]
"#,
    );
    let delivery = fixture.delivery().await;
    let all = RecheckCommand::parse(&["--all".into()]).unwrap();
    let chosen = all.choose(&delivery).unwrap();
    let commands: Vec<_> = chosen.iter().map(String::as_str).collect();
    let copy = delivery.copy().await.unwrap();
    let mut report = delivery.report().await.unwrap();
    let failed = delivery
        .rerun(&mut report, &chosen, &copy, CommandSandbox::disabled())
        .await
        .unwrap();
    assert_eq!(failed, 2);
    let results: Vec<_> = commands.iter().map(|cmd| outcome(&report, cmd)).collect();
    assert_eq!(results, [Some(CheckOutcome::Failed); 2], "{commands:?}");

    let saved = fixture.delivery().await.report().await.unwrap();
    let markdown = saved.render(ExportFormat::Markdown);
    assert!(markdown.contains(r"`true\nfalse`"), "{markdown}");
    let json: serde_json::Value = serde_json::from_str(&saved.render(ExportFormat::Json)).unwrap();
    assert_eq!(json["checks"][1]["command"], "true\nfalse");
    assert_eq!(json["checks"][1]["clean_copy"]["outcome"], "failed");
    for command in ["test 'a  b' = 'a b'", "true\nfalse"] {
        assert_eq!(outcome(&saved, command), Some(CheckOutcome::Failed));
    }
}

#[tokio::test]
async fn recheck_distinguishes_checks_that_differ_inside_quotes() {
    let fixture = Fixture::new().await;
    let single = "test 'a b' = 'a b'";
    let double = "test 'a  b' = 'a b'";
    fixture.write(
        ".bonsai/config.toml",
        &format!("[verification]\ntest = [\"{single}\", \"{double}\", \"{single}\"]\n"),
    );
    let delivery = fixture.delivery().await;
    let all = RecheckCommand::parse(&["--all".into()]).unwrap();
    assert_eq!(all.choose(&delivery).unwrap(), [single, double]);
    for selector in [double, "Configured test 2"] {
        let one = RecheckCommand::parse(&["--check".into(), selector.into()]).unwrap();
        assert_eq!(one.choose(&delivery).unwrap(), [double]);
    }
    let runs = [
        run(single, "passed", "final", "final"),
        run(double, "failed", "final", "final"),
    ];
    fixture
        .storage
        .storage
        .replace_verification_runs_snapshot(fixture.id, &runs)
        .await
        .unwrap();
    let mut report = delivery.report().await.unwrap();
    let copy = delivery.copy().await.unwrap();
    let chosen = all.choose(&delivery).unwrap();
    let failed = delivery
        .rerun(&mut report, &chosen, &copy, CommandSandbox::disabled())
        .await
        .unwrap();
    assert_eq!(failed, 1);
    let saved = fixture.delivery().await.report().await.unwrap();
    assert_eq!(saved.checks.len(), 2);
    assert_eq!(
        saved.checks[0].when_finished,
        Some(crate::verification::FinalResult::Passed)
    );
    assert_eq!(
        saved.checks[1].when_finished,
        Some(crate::verification::FinalResult::Failed)
    );
    assert_eq!(outcome(&saved, single), Some(CheckOutcome::Passed));
    assert_eq!(outcome(&saved, double), Some(CheckOutcome::Failed));
}

#[tokio::test]
async fn recheck_matches_plain_aliases_but_runs_the_project_spelling() {
    let fixture = Fixture::new().await;
    fixture.write(
        ".bonsai/config.toml",
        r#"[verification]
test = ["sh  test.sh", "sh test.sh", "echo x\\ "]
"#,
    );
    let delivery = fixture.delivery().await;
    assert_eq!(delivery.find("sh   test.sh").unwrap(), "sh  test.sh");
    assert_eq!(delivery.find("Configured test 3").unwrap(), "echo x\\ ");
    assert!(delivery.find("echo x\\").is_err());
    let all = RecheckCommand::parse(&["--all".into()]).unwrap();
    assert_eq!(all.choose(&delivery).unwrap(), ["sh  test.sh", "echo x\\ "]);
    let one = RecheckCommand::parse(&["--check".into(), "Configured test 2".into()]).unwrap();
    let chosen = one.choose(&delivery).unwrap();
    assert_eq!(chosen, ["sh test.sh"]);
    let mut report = delivery.report().await.unwrap();
    let copy = delivery.copy().await.unwrap();
    let failed = delivery
        .rerun(&mut report, &chosen, &copy, CommandSandbox::disabled())
        .await
        .unwrap();
    assert_eq!(failed, 0);
    assert_eq!(outcome(&report, "sh test.sh"), Some(CheckOutcome::Passed));
}

#[tokio::test]
async fn a_child_directory_pass_cannot_replace_the_root_check_on_recheck() {
    use crate::verification::{FinalResult, test_utils::observed_check};

    let fixture = Fixture::new().await;
    fixture.write("child/test.sh", "exit 0\n");
    fixture.deliver().await;
    // The root script rejects this ignored file. The clean copy will pass.
    fixture.write("local.txt", "");
    let root = fixture.root();
    let command = "sh test.sh";
    let runs = [
        observed_check(root, root, command, "failed").await,
        observed_check(root, &root.join("child"), command, "passed").await,
    ];
    fixture
        .storage
        .storage
        .replace_verification_runs_snapshot(fixture.id, &runs)
        .await
        .unwrap();

    let live = fixture.rerun(&[command]).await;
    let saved = fixture.delivery().await.report().await.unwrap();
    for report in [live, saved] {
        let clean: Vec<_> = report
            .checks
            .iter()
            .filter(|check| check.clean_copy.is_some())
            .collect();
        assert_eq!(clean.len(), 1, "{report:?}");
        assert_eq!(clean[0].command, command);
        assert_eq!(clean[0].when_finished, Some(FinalResult::Failed));
        assert_eq!(
            clean[0].clean_copy.as_ref().unwrap().outcome,
            CheckOutcome::Passed
        );
        let text = report.render(ExportFormat::Markdown);
        assert!(
            text.lines().any(|line| {
                line.contains("child")
                    && line.contains(command)
                    && one_line(line).ends_with("| passed | did not run |")
            }),
            "{text}"
        );
    }
}

#[tokio::test]
async fn the_original_check_needs_a_known_change_to_report_files_changed() {
    use crate::verification::{
        VerificationBinding, VerificationRunStatus, VerificationTerminalReason,
    };

    let fixture = Fixture::new().await;
    let mut unconfirmed = run("sh test.sh", "passed", "final", "final");
    let reason = VerificationTerminalReason::EnvironmentBlocked;
    let blocked = VerificationBinding::Blocked { reason };
    unconfirmed.status = VerificationRunStatus::Blocked;
    unconfirmed.terminal_reason_kind = Some(reason);
    unconfirmed.checks[0].binding = Some(blocked.clone());
    unconfirmed.checks[0].delivered_binding = Some(blocked.clone());
    unconfirmed.delivered_workspace_binding = Some(blocked);
    assert!(unconfirmed.final_files_unconfirmed());

    let runs = [run("sh build.sh", "passed", "old", "new"), unconfirmed];
    fixture
        .storage
        .storage
        .replace_verification_runs_snapshot(fixture.id, &runs)
        .await
        .unwrap();
    let live = fixture.rerun(&["sh test.sh"]).await;
    let saved = fixture.delivery().await.report().await.unwrap();
    for report in [live, saved] {
        let json: serde_json::Value =
            serde_json::from_str(&report.render(ExportFormat::Json)).unwrap();
        let row = |command| {
            json["checks"]
                .as_array()
                .unwrap()
                .iter()
                .find(|row| row["command"].as_str() == Some(command))
                .unwrap()
        };
        assert_eq!(row("sh build.sh")["when_finished"], "files_changed");
        assert_eq!(row("sh test.sh")["when_finished"], "blocked");
        assert_eq!(row("sh test.sh")["clean_copy"]["outcome"], "passed");
        let text = report.render(ExportFormat::Markdown);
        let line = text
            .lines()
            .find(|line| line.contains("sh test.sh"))
            .unwrap();
        assert!(
            line.contains("unverified") && !line.contains("files changed"),
            "{text}"
        );
    }
}

#[tokio::test]
async fn both_results_stand_side_by_side() {
    let fixture = Fixture::new().await;
    // The build passed, and then the files changed. One command is not a
    // check of the project.
    let runs = [
        run("sh build.sh", "passed", "early", "early"),
        run("rm -rf /", "passed", "final", "final"),
        run("sh  test.sh", "passed", "final", "final"),
        run(
            &format!("echo {}", "a|".repeat(40)),
            "failed",
            "final",
            "final",
        ),
    ];
    let storage = &fixture.storage.storage;
    storage
        .replace_verification_runs_snapshot(fixture.id, &runs)
        .await
        .unwrap();
    let commit = fixture.git(&["rev-parse", "HEAD"]);
    let report = fixture.rerun(&["sh test.sh", "sh leak.sh"]).await;
    let text = report.render(ExportFormat::Markdown);
    let table: Vec<&str> = text.lines().filter(|line| line.starts_with('|')).collect();
    let width = |line: &&str| line.chars().count();
    assert!(table.iter().all(|line| width(line) == width(&table[0])));
    let rows: Vec<String> = table.iter().map(|line| one_line(line)).collect();
    let long = format!("echo {}", "a|".repeat(40));
    assert_eq!(
        rows[2..],
        [
            "| `sh build.sh` | out of date: files changed later | did not run |".to_string(),
            "| `sh test.sh` | passed | passed |".to_string(),
            "| `sh leak.sh` | did not run | failed |".to_string(),
            "| `rm -rf /` | passed | did not run |".to_string(),
            format!(
                "| `{}…` | failed | did not run |",
                long[..60].replace('|', "\\|")
            ),
        ]
    );
    assert!(rows[0].ends_with(&format!("| Clean copy of {} |", short_commit(&commit))));
    assert!(text.contains("can't run again here"), "{text}");
    assert!(text.contains("`sh leak.sh` failed on the clean copy:\n\n```text\nkey "));
    let json = report.render(ExportFormat::Json);
    for export in [&text, &json] {
        assert!(!export.contains("sk-ant"), "{export}");
    }
    let json: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(json["checks"][0]["when_finished"], "files_changed");
    assert_eq!(json["checks"][1]["clean_copy"]["outcome"], "passed");

    let refused = fixture.delivery().await.find("rm -rf /").unwrap_err();
    assert!(refused.to_string().contains("not a check of this project"));
}

#[tokio::test]
async fn results_of_an_older_commit_are_out_of_date() {
    let fixture = Fixture::new().await;
    fixture.rerun(&["sh test.sh"]).await;
    let old = fixture.git(&["rev-parse", "HEAD"]);
    fixture.write("x.txt", "x again\n");
    let new = fixture.deliver().await;
    let text = |report: Report| report.render(ExportFormat::Markdown);
    let stale = format!("out of date: ran on {}", short_commit(&old));
    let report = text(fixture.delivery().await.report().await.unwrap());
    assert!(report.contains(&stale), "{report}");
    assert!(!text(fixture.rerun(&["sh test.sh"]).await).contains("out of date"));

    // The branch went on without the session.
    fixture.write("x.txt", "by hand\n");
    let tip = fixture.commit("by hand");
    let report = text(fixture.delivery().await.report().await.unwrap());
    let moved = format!(
        "`feat/x` is at `{}` now. This report is about `{}`.",
        short_commit(&tip),
        short_commit(&new)
    );
    assert!(report.contains(&moved), "{report}");
}

#[cfg(unix)]
#[tokio::test]
async fn clean_copy_requires_evidence_even_when_the_runner_exits_zero() {
    use std::os::unix::fs::PermissionsExt;

    let fixture = Fixture::new().await;
    let commands = [
        "./python3 -m unittest skipped",
        "./python3 -m unittest empty",
        "./python3 -m unittest mixed",
        "./python3 -m unittest broken || true",
        "sh build.sh",
    ];
    fixture.write(
        ".bonsai/config.toml",
        &format!("[verification]\ntest = {commands:?}\n"),
    );
    // No interpreter dependency. The runner reports on stderr like unittest.
    fixture.write(
        "python3",
        r#"#!/bin/sh
exec >&2
case "$3" in
  skipped) echo 'Ran 1 test in 0.001s'; echo 'OK (skipped=1)' ;;
  empty) echo 'Ran 0 tests in 0.001s'; echo OK ;;
  mixed) echo 'Ran 2 tests in 0.001s'; echo 'OK (skipped=1)' ;;
  broken) echo 'Ran 1 test in 0.001s'; echo 'FAILED (failures=1)'; exit 1 ;;
  *) exit 2 ;;
esac
"#,
    );
    std::fs::set_permissions(
        fixture.root().join("python3"),
        std::fs::Permissions::from_mode(0o755),
    )
    .unwrap();
    fixture.git(&["add", "--chmod=+x", "python3"]);
    fixture.deliver().await;
    let delivery = fixture.delivery().await;
    let copy = delivery.copy().await.unwrap();
    let mut report = delivery.report().await.unwrap();
    let chosen = commands.map(str::to_string);
    let count = delivery
        .rerun(&mut report, &chosen, &copy, CommandSandbox::disabled())
        .await
        .unwrap();
    assert_eq!(count, 3, "{}", report.render(ExportFormat::Markdown));
    let markdown = report.render(ExportFormat::Markdown);
    assert!(markdown.contains("OK (skipped=1)"), "{markdown}");
    let saved = delivery.report().await.unwrap();
    for report in [report, saved] {
        let json: serde_json::Value =
            serde_json::from_str(&report.render(ExportFormat::Json)).unwrap();
        let outcomes: Vec<_> = json["checks"]
            .as_array()
            .unwrap()
            .iter()
            .map(|check| check["clean_copy"]["outcome"].as_str().unwrap())
            .collect();
        assert_eq!(
            outcomes,
            ["inconclusive", "inconclusive", "passed", "failed", "passed"]
        );
        assert!(
            report
                .render(ExportFormat::Markdown)
                .contains("inconclusive")
        );
    }
}

#[tokio::test]
async fn deny_rules_and_missing_trust_keep_checks_from_running() {
    let fixture = Fixture::new().await;
    let storage = &fixture.storage.storage;
    PermissionManager::load(storage.clone(), fixture.project_id)
        .await
        .unwrap()
        .deny_for_project("sh test.sh")
        .await
        .unwrap();
    let report = fixture.rerun(&["sh test.sh", "sh build.sh"]).await;
    assert_eq!(outcome(&report, "sh test.sh"), Some(CheckOutcome::Refused));
    assert_eq!(outcome(&report, "sh build.sh"), Some(CheckOutcome::Passed));
    let text = report.render(ExportFormat::Markdown);
    assert!(text.contains("not allowed by permission rules"), "{text}");

    fixture.trust(WorkspaceTrust::Restricted).await;
    let delivery = fixture.delivery().await;
    assert!(delivery.checks.is_empty());
    let error = delivery.find("sh build.sh").unwrap_err().to_string();
    assert!(error.contains("trusted project"), "{error}");
}

#[tokio::test]
async fn a_key_in_a_command_is_not_repeated_in_an_error() {
    let fixture = Fixture::new().await;
    let key = "sk-ant-api03-abcdefghijklmnopqrstuvwxyz0123456789";
    fixture.write(
        ".bonsai/config.toml",
        &format!("[verification]\ntest = [\"KEY={key} sh test.sh\"]\n"),
    );
    let unknown = format!("nope\n{key}");
    let error = fixture.delivery().await.find(&unknown).unwrap_err();
    let error = error.to_string();
    assert_eq!(error.lines().count(), 1);
    assert!(error.contains("sh test.sh"), "{error}");
    assert!(!error.contains(key), "{error}");
}

#[tokio::test]
async fn a_session_without_a_commit_is_named() {
    let storage = TestStorage::new().await;
    let load = |session| Delivery::load(storage.storage.clone(), storage.project_path(), session);
    let error = load(None).await.unwrap_err().to_string();
    assert!(error.contains("/finish"), "{error}");
    let id = storage.start_session().await;
    let error = load(Some(id)).await.unwrap_err().to_string();
    assert!(error.contains("has not committed its work"), "{error}");
}

#[test]
fn arguments_and_answers_choose_the_checks() {
    let parse = |args: &str| {
        let args: Vec<String> = args.split_whitespace().map(ToString::to_string).collect();
        RecheckCommand::parse(&args)
    };
    assert_eq!(
        parse("#12 --check a --check b --format json -o out.md").unwrap(),
        RecheckCommand {
            session: Some(SessionId::from_raw(12)),
            selection: Selection::Named(vec!["a".into(), "b".into()]),
            format: Some(ExportFormat::Json),
            output: Some("out.md".into()),
        }
    );
    assert_eq!(parse("--all").unwrap().selection, Selection::All);
    for wrong in ["0", "x", "1 2", "--check", "--all --check a", "--nope"] {
        assert_eq!(parse(wrong).unwrap_err().to_string(), USAGE, "{wrong}");
    }

    let checks = ["a", "b"].map(|command| VerificationCheck {
        name: String::new(),
        command: command.into(),
    });
    let pick = |answer: &str| picked(answer, &checks).map_err(|error| error.to_string());
    assert_eq!(pick("all").unwrap(), ["a", "b"]);
    assert_eq!(pick("2, 1").unwrap(), ["b", "a"]);
    assert!(pick("").unwrap().is_empty() && pick("n").unwrap().is_empty());
    for wrong in ["0", "3", "x"] {
        assert_eq!(
            pick(wrong).unwrap_err(),
            format!("There is no check {wrong}.")
        );
    }
}
