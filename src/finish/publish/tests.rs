use super::*;

/// A repository with a local bare remote, and a stand-in `gh` that answers
/// from files and logs each call.
struct Fixture {
    dir: tempfile::TempDir,
}

impl Fixture {
    /// `main` is pushed; `feat/x` is one commit ahead and only local.
    fn new() -> Self {
        let dir = tempfile::TempDir::new().unwrap();
        let fixture = Self { dir };
        std::fs::create_dir_all(fixture.repo()).unwrap();
        std::fs::create_dir_all(fixture.path("answers")).unwrap();
        fixture.git(&["init", "--quiet", "--initial-branch=main"]);
        for (key, value) in [
            ("user.name", "Ada Example"),
            ("user.email", "ada@example.com"),
            ("commit.gpgsign", "false"),
            (
                "core.hooksPath",
                fixture.path("repo/.git/hooks").to_str().unwrap(),
            ),
        ] {
            fixture.git(&["config", key, value]);
        }
        let remote = fixture.path("remote.git");
        fixture.git(&["init", "--quiet", "--bare", remote.to_str().unwrap()]);
        fixture.git(&["remote", "add", "origin", remote.to_str().unwrap()]);
        fixture.commit("base.txt", "initial");
        fixture.git(&["push", "--quiet", "origin", "main"]);
        fixture.git(&["switch", "--quiet", "-c", "feat/x"]);
        fixture.commit("x.txt", "feat: add x");
        fixture.answer(
            "repo",
            r#"{"nameWithOwner":"ada/project","url":"https://github.com/ada/project","isFork":false,"parent":null,"defaultBranchRef":{"name":"main"}}"#,
        );
        fixture.answer("list", "[]");
        fixture.answer("create", "https://github.com/ada/project/pull/7");
        let gh = fixture.path("gh");
        crate::util::git::write_test_script(
            &gh,
            &format!(
                "#!/bin/sh\ncd '{}'\nprintf '%s\\n' \"$*\" >> calls\ncase \"$1 $2 $3\" in\n'repo view https://github.com/upstream/'*) cat parent;;\n'repo view '*) cat repo;;\n'pr list '*) cat list;;\n'pr view '*) cat view;;\n'pr create '*) cat > body; if test -e refuse; then cat refuse >&2; exit 1; fi; cat create;;\nesac\n",
                fixture.path("answers").display()
            ),
        );
        fixture
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    fn repo(&self) -> PathBuf {
        self.path("repo")
    }

    fn answer(&self, name: &str, text: &str) {
        std::fs::write(self.path("answers").join(name), text).unwrap();
    }

    fn calls(&self) -> String {
        std::fs::read_to_string(self.path("answers/calls")).unwrap_or_default()
    }

    fn git(&self, args: &[&str]) -> String {
        let output = std::process::Command::new("git")
            .arg("-C")
            .arg(self.repo())
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap().trim().to_string()
    }

    fn commit(&self, path: &str, message: &str) {
        std::fs::write(self.repo().join(path), message).unwrap();
        self.git(&["add", path]);
        self.git(&["commit", "--quiet", "-m", message]);
    }

    /// Branches on the remote.
    fn pushed(&self) -> String {
        let remote = self.path("remote.git");
        self.git(&[
            "--git-dir",
            remote.to_str().unwrap(),
            "for-each-ref",
            "--format=%(refname:short) %(objectname)",
        ])
    }

    fn publisher(&self) -> Publisher {
        Publisher::with_gh(&self.repo(), &self.path("gh"))
    }
}

fn request(preview: &PublishPreview) -> PublishRequest {
    PublishRequest {
        revision: preview.revision.clone(),
        branch: preview.branch.clone(),
        title: preview.title.clone(),
        body: "Why it matters".into(),
    }
}

#[tokio::test]
async fn a_preview_names_the_destination_and_sends_nothing() {
    let fixture = Fixture::new();
    let before = fixture.pushed();

    let preview = fixture.publisher().preview("feat/x").await.unwrap();

    assert_eq!(preview.remote, "origin");
    assert_eq!(preview.url, fixture.path("remote.git").to_str().unwrap());
    assert_eq!(preview.repository, "ada/project");
    assert_eq!(preview.base, "main");
    assert_eq!(preview.commits, ["feat: add x"]);
    assert_eq!(preview.title, "feat: add x");
    assert_eq!(preview.pull_request, None);
    assert_eq!(preview.blocked, None);
    assert_eq!(fixture.pushed(), before);
    assert!(!fixture.calls().contains("pr create"));
}

#[tokio::test]
async fn publishing_pushes_the_branch_and_opens_a_draft() {
    let fixture = Fixture::new();
    let publisher = fixture.publisher();
    let preview = publisher.preview("feat/x").await.unwrap();

    let receipt = publisher.publish(&request(&preview)).await.unwrap();

    assert_eq!(receipt.url, "https://github.com/ada/project/pull/7");
    assert!(receipt.created);
    assert!(
        fixture
            .pushed()
            .contains(&format!("feat/x {}", preview.commit))
    );
    assert!(fixture.calls().contains(
        "pr create --draft --repo https://github.com/ada/project --base main --head feat/x --title feat: add x --body-file -"
    ));
    assert_eq!(
        std::fs::read_to_string(fixture.path("answers/body")).unwrap(),
        "Why it matters"
    );
    assert_eq!(
        fixture.git(&["rev-parse", "--abbrev-ref", "feat/x@{upstream}"]),
        "origin/feat/x"
    );
}

#[tokio::test]
async fn a_moved_branch_or_destination_needs_a_new_yes() {
    let fixture = Fixture::new();
    let publisher = fixture.publisher();
    let preview = publisher.preview("feat/x").await.unwrap();
    let before = fixture.pushed();

    fixture.commit("later.txt", "later work");
    assert!(matches!(
        publisher.publish(&request(&preview)).await,
        Err(FinishError::Changed)
    ));
    let preview = publisher.preview("feat/x").await.unwrap();
    assert_eq!(preview.commit_count, 2);
    assert_eq!(preview.body, "- feat: add x\n- later work");
    let elsewhere = fixture.path("elsewhere.git");
    fixture.git(&["init", "--quiet", "--bare", elsewhere.to_str().unwrap()]);
    fixture.git(&["remote", "set-url", "origin", elsewhere.to_str().unwrap()]);
    assert!(matches!(
        publisher.publish(&request(&preview)).await,
        Err(FinishError::Changed)
    ));
    assert_eq!(fixture.pushed(), before);
    assert!(!fixture.calls().contains("pr create"));
}

#[tokio::test]
async fn an_open_pull_request_is_updated() {
    let fixture = Fixture::new();
    fixture.answer(
        "list",
        r#"[{"number":3,"url":"https://github.com/ada/project/pull/3","title":"Someone else's","state":"OPEN","isDraft":false,"statusCheckRollup":[],"headRepositoryOwner":{"login":"stranger"}},
            {"number":4,"url":"https://github.com/ada/project/pull/4","title":"Mine","state":"OPEN","isDraft":true,"statusCheckRollup":[],"headRepositoryOwner":{"login":"Ada"}}]"#,
    );
    let publisher = fixture.publisher();
    let preview = publisher.preview("feat/x").await.unwrap();
    assert_eq!(preview.pull_request.as_ref().unwrap().number, 4);

    let receipt = publisher.publish(&request(&preview)).await.unwrap();

    assert!(!receipt.created);
    assert_eq!(receipt.url, "https://github.com/ada/project/pull/4");
    assert!(fixture.pushed().contains("feat/x"));
    assert!(!fixture.calls().contains("pr create"));
}

#[tokio::test]
async fn a_fork_opens_the_pull_request_in_its_parent() {
    let fixture = Fixture::new();
    fixture.answer(
        "repo",
        r#"{"nameWithOwner":"ada/project","url":"https://github.com/ada/project","isFork":true,"parent":{"name":"project","owner":{"login":"upstream"}},"defaultBranchRef":{"name":"main"}}"#,
    );
    fixture.answer(
        "parent",
        r#"{"nameWithOwner":"upstream/project","url":"https://github.com/upstream/project","isFork":false,"parent":null,"defaultBranchRef":{"name":"main"}}"#,
    );
    let publisher = fixture.publisher();
    let preview = publisher.preview("feat/x").await.unwrap();
    assert_eq!(preview.repository, "upstream/project");

    publisher.publish(&request(&preview)).await.unwrap();

    assert!(fixture.calls().contains(
        "pr create --draft --repo https://github.com/upstream/project --base main --head ada:feat/x"
    ));
}

#[tokio::test]
async fn unpublishable_branches_say_why_and_send_nothing() {
    let fixture = Fixture::new();
    let publisher = fixture.publisher();
    let before = fixture.pushed();
    let main = publisher.preview("main").await.unwrap();
    assert!(main.blocked.as_deref().unwrap().contains("default branch"));
    assert!(matches!(
        publisher.publish(&request(&main)).await,
        Err(FinishError::Invalid(_))
    ));
    fixture.git(&["branch", "feat/empty", "main"]);
    let empty = publisher.preview("feat/empty").await.unwrap();
    assert!(empty.blocked.as_deref().unwrap().contains("no commits"));
    assert!(matches!(
        publisher.preview("feat/missing").await,
        Err(FinishError::Invalid(_))
    ));
    fixture.git(&["remote", "remove", "origin"]);
    assert!(matches!(
        publisher.preview("feat/x").await,
        Err(FinishError::Invalid(message)) if message.contains("no remote")
    ));
    assert_eq!(fixture.pushed(), before);
}

#[tokio::test]
async fn a_refused_push_or_pull_request_says_how_far_it_got() {
    let fixture = Fixture::new();
    let hook = fixture.path("repo/.git/hooks/pre-push");
    std::fs::create_dir_all(hook.parent().unwrap()).unwrap();
    crate::util::git::write_test_script(&hook, "#!/bin/sh\necho tests failed >&2\nexit 1\n");
    let publisher = fixture.publisher();
    let preview = publisher.preview("feat/x").await.unwrap();
    let before = fixture.pushed();
    let error = publisher.publish(&request(&preview)).await.unwrap_err();
    assert!(
        format!("{:#}", anyhow::Error::from(error)).contains("tests failed"),
        "the hook's reason is passed on"
    );
    assert_eq!(fixture.pushed(), before);

    std::fs::remove_file(&hook).unwrap();
    fixture.answer("refuse", "no permission");
    let error = publisher.publish(&request(&preview)).await.unwrap_err();
    let error = format!("{:#}", anyhow::Error::from(error));
    assert!(error.contains("was pushed to origin"), "{error}");
    assert!(error.contains("no permission"), "{error}");

    // The same yes still stands, so trying again finishes the job.
    std::fs::remove_file(fixture.path("answers/refuse")).unwrap();
    assert!(publisher.publish(&request(&preview)).await.unwrap().created);
}

#[tokio::test]
async fn status_counts_check_runs_and_commit_statuses() {
    let fixture = Fixture::new();
    fixture.answer(
        "view",
        r#"{"number":7,"url":"https://github.com/ada/project/pull/7","title":"feat: add x","state":"OPEN","isDraft":true,"headRepositoryOwner":{"login":"ada"},"statusCheckRollup":[
            {"name":"build","status":"COMPLETED","conclusion":"SUCCESS"},
            {"name":"docs","status":"COMPLETED","conclusion":"SKIPPED"},
            {"name":"lint","status":"COMPLETED","conclusion":"FAILURE"},
            {"name":"bench","status":"COMPLETED","conclusion":"CANCELLED"},
            {"name":"test","status":"IN_PROGRESS","conclusion":""},
            {"context":"deploy","state":"PENDING"},
            {"context":"coverage","state":"ERROR"}]}"#,
    );
    let status = fixture
        .publisher()
        .status("https://github.com/ada/project/pull/7")
        .await
        .unwrap();
    assert_eq!((status.number, status.draft), (7, true));
    assert_eq!(status.state, "open");
    assert_eq!(
        status.checks,
        Checks {
            passed: 2,
            failed: 2,
            pending: 2,
            cancelled: 1,
            failures: vec!["lint".into(), "coverage".into()],
        }
    );
}

#[tokio::test]
async fn a_missing_gh_is_named() {
    let fixture = Fixture::new();
    let publisher = Publisher::with_gh(&fixture.repo(), &fixture.path("nowhere"));
    let error = publisher.preview("feat/x").await.unwrap_err();
    assert!(error.to_string().contains("Install the GitHub CLI"));
}

#[test]
fn shown_addresses_hold_no_credentials() {
    assert_eq!(
        without_credentials("https://ada:token@github.com/ada/project.git"),
        "https://github.com/ada/project.git"
    );
    assert_eq!(
        without_credentials("git@github.com:ada/project.git"),
        "git@github.com:ada/project.git"
    );
    assert_eq!(
        without_credentials("ssh://git@github.com/ada/project"),
        "ssh://git@github.com/ada/project"
    );
}

#[tokio::test]
async fn the_description_names_the_issue_and_the_checks_of_the_session() {
    use crate::storage::test_utils::TestStorage;
    let fixture = Fixture::new();
    let sessions = TestStorage::new().await;
    let id = sessions.start_session().await;
    let issue = crate::forge::IssueAddress::parse("https://github.com/ada/project/issues/3");
    sessions
        .storage
        .record_session_issue(id, &issue.unwrap())
        .await
        .unwrap();
    let mut preview = fixture.publisher().preview("feat/x").await.unwrap();

    // Another issue whose number only starts the same.
    preview.body = "Closes #30\n".into();
    preview
        .describe_session(&sessions.storage, id)
        .await
        .unwrap();
    assert_eq!(preview.body, "Closes #30\n\nCloses #3\n");
    preview
        .describe_session(&sessions.storage, id)
        .await
        .unwrap();
    assert_eq!(preview.body, "Closes #30\n\nCloses #3\n");

    // Too long already: it is left as it is.
    preview.body = "x".repeat(MAX_BODY_BYTES);
    preview
        .describe_session(&sessions.storage, id)
        .await
        .unwrap();
    assert_eq!(preview.body.len(), MAX_BODY_BYTES);

    // The issue is in the parent of a fork, or somewhere else.
    preview.repository = "bob/project".into();
    preview.body.clear();
    preview
        .describe_session(&sessions.storage, id)
        .await
        .unwrap();
    assert_eq!(preview.body, "Closes ada/project#3\n");

    // Results on the final files are named, in the order they came.
    let runs = [
        run("cargo doc", "passed", "old", "old"),
        run("cargo test", "failed", "old", "old"),
        run("cargo  test", "passed", "new", "new"),
        run("cargo build", "passed", "old", "new"),
        run("echo `date`", "passed", "new", "new"),
        run("cargo clippy", "failed", "new", "new"),
    ];
    sessions
        .storage
        .replace_verification_runs_snapshot(id, &runs)
        .await
        .unwrap();
    preview.body = "Why".into();
    preview
        .describe_session(&sessions.storage, id)
        .await
        .unwrap();
    assert_eq!(
        preview.body,
        "Why\n\nCloses ada/project#3\n\nChecks when bonsai finished:\n\n- `cargo test`: passed\n- `` echo `date` ``: passed\n- `cargo clippy`: failed\n"
    );
}

/// One check that saw the files `seen`, in a run that ended with `delivered`.
fn run(command: &str, status: &str, seen: &str, delivered: &str) -> VerificationRunRecord {
    let binding = |files: &str| {
        serde_json::json!({
            "state": "bound",
            "digest": format!("{command} {files}"),
            "identity": {
                "repository_root": "/repo/.git", "worktree_root": "/repo",
                "project_root": "/repo", "head_oid": "c1", "index_digest": "i",
                "tracked_worktree_digest": files, "untracked_inputs": {},
                "command_cwd": "/repo", "command_fingerprint": command,
                "toolchain_environment_fingerprint": "t"
            }
        })
    };
    serde_json::from_value(serde_json::json!({
        "kind": "test", "status": status,
        "checks": [{
            "name": command, "command": command, "status": status, "tool_call_id": null,
            "exit_code": i32::from(status != "passed"), "completed_at_ms": 1,
            "attempt_count": 1, "last_failure_signature": null, "binding": binding(seen),
            "delivered_binding": binding(delivered), "attempt_timestamps_ms": [1],
            "failure_signatures": [], "terminal_reason_kind": null, "shared_job_key": null
        }],
        "started_at_ms": 1, "finished_at_ms": 2, "observed_final_workspace": true,
        "workspace_changes_after_last_check": [], "repair_attempts": 0,
        "reasoning_escalations": [], "terminal_reason": null, "terminal_reason_kind": null,
        "delivered_workspace_binding": binding(delivered), "shared_job_key": null
    }))
    .unwrap()
}
