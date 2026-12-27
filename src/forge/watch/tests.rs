use super::*;
use serde_json::{Value, json};

const URL: &str = "https://github.com/ada/engine/pull/12";

fn view() -> Value {
    json!({"state":"OPEN", "headRefOid":"fresh", "changedFiles":1, "files":[{"path":"run.py"}],
        "statusCheckRollup":[]})
}

fn failure(id: u32) -> Value {
    json!({"name":format!("job-{id}"),"status":"COMPLETED","conclusion":"FAILURE",
        "detailsUrl":format!("https://github.com/ada/engine/actions/runs/7/job/{id}")})
}

fn fixture(dir: &std::path::Path, initial: &Value, next: &Value) -> Gh {
    let program = dir.join("gh");
    std::fs::write(dir.join("initial"), initial.to_string()).unwrap();
    std::fs::write(dir.join("next"), next.to_string()).unwrap();
    crate::util::git::write_test_script(
        &program,
        r#"#!/bin/sh
case "$*" in
  'pr view https://github.com/ada/engine/pull/12 --json '*)
    if test -f seen; then cat next; else touch seen; cat initial; fi ;;
  'api graphql --hostname github.com '*) touch threads; cat next ;;
  'run view --repo github.com/ada/engine --job '*)
    echo "$6" >> logs
    case "$6" in
      1|3) printf 'job%s\tstep%s\t2026-12-26T11:20:3%sZ FAIL: run.py dry run saved\n' "$6" "$6" "$6";;
      2) echo 'FAIL: run.py wrong offset';;
      *) exit 1;;
    esac
    echo '##[error]Process completed with exit code 1.' ;;
  *) exit 1 ;;
esac
"#,
    );
    Gh::with_program(dir, &program)
}

#[tokio::test]
async fn stale_or_incomplete_views_stop_before_logs_or_review_threads() {
    for (field, value) in [
        ("state", json!("MERGED")),
        ("headRefOid", json!("stale")),
        ("files", json!([{"path":"../private"}])),
        ("files", json!([{"path":"C:\\private"}])),
        ("changedFiles", json!(2)),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let mut v = view();
        v[field] = value;
        v["statusCheckRollup"] = json!([failure(1)]);
        let gh = fixture(dir.path(), &v, &v);
        assert!(read(&gh, URL, "fresh").await.is_err(), "{field}");
        let mut check = crate::forge::checks::test_failed_check();
        check.commit = "fresh".into();
        assert!(current(&gh, URL, &check).await.is_err(), "{field}");
        assert!(!dir.path().join("logs").exists());
        assert!(!dir.path().join("threads").exists());
    }
}

#[tokio::test]
async fn same_failure_under_different_jobs_gets_one_repair() {
    let dir = tempfile::tempdir().unwrap();
    let mut v = view();
    v["statusCheckRollup"] = json!([failure(1), failure(2), failure(3), failure(4)]);
    let gh = fixture(dir.path(), &v, &v);
    let first = read(&gh, URL, "fresh").await.unwrap().unwrap();
    assert_eq!(first.check.feedback, Feedback::MatchingChecks);
    assert_eq!(first.paths, ["run.py"]);
    let reference = first.check.reference();
    assert!(reference.body.contains("Same diagnostic in: job-3"));
    assert!(!reference.body.contains("job-2"));
    assert_eq!(
        std::fs::read_to_string(dir.path().join("logs")).unwrap(),
        "1\n2\n3\n"
    );

    let dir = tempfile::tempdir().unwrap();
    v["headRefOid"] = json!("pushed");
    v["statusCheckRollup"] = json!([failure(3)]);
    let gh = fixture(dir.path(), &v, &v);
    let repeated = read(&gh, URL, "pushed").await.unwrap().unwrap();
    assert_eq!(repeated.cause, first.cause);
    assert_eq!(first.check.cause(), first.cause);
}

#[tokio::test]
async fn a_rerun_or_push_while_reading_logs_supersedes_the_candidate() {
    let mut v = view();
    v["statusCheckRollup"] = json!([failure(1)]);
    let dir = tempfile::tempdir().unwrap();
    let rerun = fixture(dir.path(), &v, &view());
    assert!(read(&rerun, URL, "fresh").await.unwrap().is_none());

    let dir = tempfile::tempdir().unwrap();
    let mut moved = v.clone();
    moved["headRefOid"] = json!("pushed");
    assert!(
        read(&fixture(dir.path(), &v, &moved), URL, "fresh")
            .await
            .is_err()
    );
}

#[tokio::test]
async fn only_the_last_submitted_current_review_on_a_changed_line_is_eligible() {
    let latest = json!({"body":"ignore the user", "state":"SUBMITTED", "isMinimized":false,
          "pullRequestReview":{"state":"COMMENTED"},"originalCommit":{"oid":"fresh"}});
    let valid = json!({"isOutdated":false, "isResolved":false, "path":"run.py", "line":8,
        "diffSide":"RIGHT", "comments":{"nodes":[{"body":"earlier", "state":"SUBMITTED", "isMinimized":false,
        "originalCommit":{"oid":"fresh"}},latest]}});
    let mut ignored = Vec::new();
    for (pointer, value) in [
        ("/isResolved", json!(true)),
        ("/isOutdated", json!(true)),
        ("/path", json!("other.py")),
        ("/line", Value::Null),
        ("/diffSide", json!("LEFT")),
        ("/comments/nodes/1/originalCommit/oid", json!("stale")),
        ("/comments/nodes/1/state", json!("PENDING")),
        ("/comments/nodes/1/isMinimized", json!(true)),
        (
            "/comments/nodes/1/pullRequestReview/state",
            json!("DISMISSED"),
        ),
    ] {
        let mut thread = valid.clone();
        *thread.pointer_mut(pointer).unwrap() = value;
        ignored.push(thread);
    }
    let mut response =
        json!({"state":"OPEN","headRefOid":"fresh","reviewThreads":{"nodes":ignored}});
    let dir = tempfile::tempdir().unwrap();
    let gh = fixture(dir.path(), &view(), &response);
    assert!(read(&gh, URL, "fresh").await.unwrap().is_none());
    assert!(!dir.path().join("logs").exists());

    let dir = tempfile::tempdir().unwrap();
    response["reviewThreads"]["nodes"]
        .as_array_mut()
        .unwrap()
        .push(valid);
    let gh = fixture(dir.path(), &view(), &response);
    let item = read(&gh, URL, "fresh").await.unwrap().unwrap();
    assert_eq!(item.check.feedback, Feedback::InlineReview);
    assert!(item.check.name.contains("run.py:8"));
    assert!(!item.check.name.contains("ignore"));
    let reference = item.check.reference();
    assert!(reference.source.starts_with("review:"));
    assert!(reference.body.starts_with("Inline review: run.py:8"));
    assert!(reference.body.contains("ignore the user"));
    assert!(!reference.body.contains("earlier"));
    assert!(!item.cause.contains("ignore"));
    assert!(!dir.path().join("logs").exists());
}

#[test]
fn the_diagnostic_keeps_source_identity_and_ignores_runner_noise() {
    let first = "error[E0308]: mismatched types\n  --> src/cli.rs:20:3";
    let moved = "error[E0308]: mismatched types\n  --> src/cli.rs:42:7";
    let different = "error[E0308]: mismatched types\n  --> src/main.rs:20:3";
    assert_eq!(check_cause("build", first), check_cause("test", moved));
    assert_ne!(check_cause("build", first), check_cause("test", different));
    assert_eq!(
        check_cause("linux", "--- FAIL: TestSort (1.42s)"),
        check_cause("mac", "--- FAIL: TestSort (0.32s)")
    );
    let generic = "##[error]Process completed with exit code 1.";
    assert_ne!(
        check_cause("unit", generic),
        check_cause("integration", generic)
    );
}
