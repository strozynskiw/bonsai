use super::*;
use crate::recheck::{CheckOutcome, RecheckedCommand};
use crate::verification::final_results;
use crate::verification::test_utils::run;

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

async fn approved(
    publisher: &Publisher,
    preview: &PublishPreview,
) -> Result<PublishReceipt, FinishError> {
    let db = crate::storage::test_utils::TestStorage::new().await;
    let id = db.start_session().await;
    publisher.publish(&request(preview), &db.storage, id).await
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
async fn a_valid_destination_cannot_publish_someone_elses_later_commit() {
    let fixture = Fixture::new();
    let publisher = fixture.publisher();
    let db = crate::storage::test_utils::TestStorage::new().await;
    let id = db.start_session().await;
    let saved = fixture.git(&["rev-parse", "feat/x"]);
    db.storage
        .record_session_commit(id, "feat/x", &saved)
        .await
        .unwrap();
    fixture.commit("next.txt", "a different author");
    let later = publisher.preview("feat/x").await.unwrap();
    assert_ne!(saved, later.commit);
    let before = fixture.pushed();
    let calls = fixture.calls();
    let result = publisher.publish(&request(&later), &db.storage, id).await;
    assert!(matches!(result, Err(FinishError::Changed)), "{result:?}");
    assert_eq!(fixture.calls(), calls, "a stale commit must fail before gh");
    assert_eq!(fixture.pushed(), before);
    assert!(
        db.storage
            .recent_authorization_decisions(id, 10)
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn publishing_requires_a_durable_approval_before_any_push() {
    let fixture = Fixture::new();
    let publisher = fixture.publisher();
    let preview = publisher.preview("feat/x").await.unwrap();
    let before = fixture.pushed();
    let db = crate::storage::test_utils::TestStorage::new().await;
    let id = db.start_session().await;
    let missing = SessionId::from_raw(id.as_i64() + 1);
    let intent = request(&preview);

    assert!(
        publisher
            .publish(&intent, &db.storage, missing)
            .await
            .is_err(),
        "published with no session {missing}"
    );
    assert_eq!(fixture.pushed(), before);
    assert!(!fixture.calls().contains("pr create"));

    fixture.answer("refuse", "no permission");
    assert!(publisher.publish(&intent, &db.storage, id).await.is_err());
    assert!(fixture.pushed().contains("feat/x"));
    let approvals = db
        .storage
        .recent_authorization_decisions(id, 10)
        .await
        .unwrap();
    assert_eq!(approvals.len(), 1);
    let approval = &approvals[0];
    assert_eq!(approval.effects, ["remote-write"]);
    assert_eq!(approval.decision, "allow");
    assert!(approval.subject.contains(&preview.commit));
    assert!(approval.subject.contains("feat/x"));
    assert!(approval.subject.contains("ada/project"));
    assert!(!approval.subject.contains(&intent.body));
    assert!(!approval.subject.contains(&preview.url));
}

#[tokio::test]
async fn publishing_pushes_the_branch_and_opens_a_draft() {
    let fixture = Fixture::new();
    let publisher = fixture.publisher();
    let preview = publisher.preview("feat/x").await.unwrap();

    let db = crate::storage::test_utils::TestStorage::new().await;
    let id = db.start_session().await;
    let receipt = publisher
        .publish(&request(&preview), &db.storage, id)
        .await
        .unwrap();

    assert_eq!(receipt.url, "https://github.com/ada/project/pull/7");
    assert!(receipt.created);
    assert_eq!(serde_json::json!(receipt)["linked"], true);
    let saved = db.storage.session_branch(id).await.unwrap().unwrap();
    assert_eq!(saved.branch, receipt.branch);
    assert_eq!(saved.commit, receipt.commit);
    assert_eq!(
        saved.pull_request_url.as_deref(),
        Some(receipt.url.as_str())
    );
    assert_eq!(
        crate::tui::finish::publish_text(&receipt),
        "Pushed feat/x and opened a draft pull request: https://github.com/ada/project/pull/7"
    );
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
        approved(&publisher, &preview).await,
        Err(FinishError::Changed)
    ));
    let preview = publisher.preview("feat/x").await.unwrap();
    assert_eq!(preview.commit_count, 2);
    assert_eq!(preview.body, "- feat: add x\n- later work");
    let elsewhere = fixture.path("elsewhere.git");
    fixture.git(&["init", "--quiet", "--bare", elsewhere.to_str().unwrap()]);
    fixture.git(&["remote", "set-url", "origin", elsewhere.to_str().unwrap()]);
    assert!(matches!(
        approved(&publisher, &preview).await,
        Err(FinishError::Changed)
    ));
    assert_eq!(fixture.pushed(), before);
    assert!(!fixture.calls().contains("pr create"));
}

#[tokio::test]
async fn changing_the_pull_request_invalidates_publication_approval() {
    let fixture = Fixture::new();
    let publisher = fixture.publisher();
    let before = fixture.pushed();
    let draft = publisher.preview("feat/x").await.unwrap();
    let opened = |number| {
        serde_json::json!([{
            "number":number,"url":format!("https://github.com/ada/project/pull/{number}"),
            "title":"New feature","state":"OPEN","baseRefName":"main","headRepositoryOwner":{"login":"ada"}
        }])
        .to_string()
    };

    fixture.answer("list", &opened(4));
    let update = publisher.preview("feat/x").await.unwrap();
    assert!(matches!(
        approved(&publisher, &draft).await,
        Err(FinishError::Changed)
    ));
    fixture.answer("list", &opened(4).replace("github.com", "git.example"));
    assert!(matches!(
        approved(&publisher, &update).await,
        Err(FinishError::Changed)
    ));
    fixture.answer("list", &opened(5));
    assert!(matches!(
        approved(&publisher, &update).await,
        Err(FinishError::Changed)
    ));
    fixture.answer("list", "[]");
    assert!(matches!(
        approved(&publisher, &update).await,
        Err(FinishError::Changed)
    ));
    assert_eq!(fixture.pushed(), before);
    assert!(!fixture.calls().contains("pr create"));
}

#[tokio::test]
async fn a_branch_updating_several_bases_cannot_be_approved_as_one_pull_request() {
    let fixture = Fixture::new();
    let mut list: serde_json::Value = serde_json::from_str(&open_on("main")).unwrap();
    let mut second: serde_json::Value = serde_json::from_str(&open_on("release")).unwrap();
    second[0]["number"] = 5.into();
    second[0]["url"] = "https://github.com/ada/project/pull/5".into();
    list.as_array_mut().unwrap().push(second[0].take());
    fixture.answer("list", &list.to_string());
    let before = fixture.pushed();
    let error = fixture.publisher().preview("feat/x").await.unwrap_err();
    assert!(error.to_string().contains("several open pull requests"));
    assert_eq!(fixture.pushed(), before);
}

#[tokio::test]
async fn an_open_pull_request_is_updated() {
    let fixture = Fixture::new();
    fixture.answer(
        "list",
        r#"[{"number":3,"url":"https://github.com/ada/project/pull/3","title":"Someone else's","state":"OPEN","isDraft":false,"statusCheckRollup":[],"baseRefName":"main","headRepositoryOwner":{"login":"stranger"}},
            {"number":4,"url":"https://github.com/ada/project/pull/4","title":"Mine","state":"OPEN","isDraft":true,"statusCheckRollup":[],"baseRefName":"main","headRepositoryOwner":{"login":"Ada"}}]"#,
    );
    let publisher = fixture.publisher();
    let preview = publisher.preview("feat/x").await.unwrap();
    assert_eq!(preview.pull_request.as_ref().unwrap().number, 4);

    let receipt = approved(&publisher, &preview).await.unwrap();

    assert!(!receipt.created);
    assert_eq!(receipt.url, "https://github.com/ada/project/pull/4");
    assert!(fixture.pushed().contains("feat/x"));
    assert!(!fixture.calls().contains("pr create"));
}

#[tokio::test]
async fn publishing_preserves_the_receipt_when_the_session_link_fails() {
    let fixture = Fixture::new();
    fixture.git(&["push", "--quiet", "origin", "main:feat/x"]);
    fixture.answer("list", &open_on("main"));
    let publisher = fixture.publisher();
    let preview = publisher.preview("feat/x").await.unwrap();
    let db = crate::storage::test_utils::TestStorage::new().await;
    let id = db.start_session().await;
    db.storage
        .record_session_commit(id, &preview.branch, &preview.commit)
        .await
        .unwrap();
    db.storage
        .with_session_snapshot_tx("refuse only the PR link", async |tx, _| {
            sqlx::query(
                "CREATE TRIGGER reject_link BEFORE UPDATE OF pull_request_url ON session_branches
                 WHEN NEW.pull_request_url IS NOT NULL
                 BEGIN SELECT RAISE(ABORT, 'private database diagnostic'); END",
            )
            .execute(&mut **tx)
            .await?;
            Ok(())
        })
        .await
        .unwrap();

    let receipt = publisher
        .publish(&request(&preview), &db.storage, id)
        .await
        .unwrap();

    assert!(!receipt.created);
    assert_eq!(receipt.url, "https://github.com/ada/project/pull/4");
    assert_eq!(receipt.commit, preview.commit);
    assert!(
        fixture
            .pushed()
            .contains(&format!("feat/x {}", receipt.commit))
    );
    assert!(!fixture.calls().contains("pr create"));
    let saved = db.storage.session_branch(id).await.unwrap().unwrap();
    assert_eq!(saved.commit, receipt.commit);
    assert_eq!(saved.pull_request_url, None);
    let approvals = db
        .storage
        .recent_authorization_decisions(id, 10)
        .await
        .unwrap();
    assert_eq!(approvals.len(), 1);
    assert_eq!(approvals[0].decision, "allow");

    let response = serde_json::json!(receipt);
    assert_eq!(response["linked"], false);
    assert!(!response.to_string().contains("private database diagnostic"));
    let text = crate::tui::finish::publish_text(&receipt);
    assert!(text.contains("Pushed feat/x") && text.contains(&receipt.url));
    assert!(text.contains("could not save") && text.contains("session"));
    assert!(!text.contains("private database diagnostic"));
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

    approved(&publisher, &preview).await.unwrap();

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
        approved(&publisher, &main).await,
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
async fn a_new_base_during_the_push_needs_a_new_approval_for_the_draft() {
    let fixture = Fixture::new();
    let publisher = fixture.publisher();
    let preview = publisher.preview("feat/x").await.unwrap();
    assert_eq!(preview.base, "main");

    // Change the answer only after the final pre-push preview has succeeded.
    fixture.answer(
        "retargeted",
        r#"{"nameWithOwner":"ada/project","url":"https://github.com/ada/project","isFork":false,"parent":null,"defaultBranchRef":{"name":"release"}}"#,
    );
    let hook = fixture.path("repo/.git/hooks/pre-push");
    std::fs::create_dir_all(hook.parent().unwrap()).unwrap();
    crate::util::git::write_test_script(
        &hook,
        &format!(
            "#!/bin/sh\ncd '{}' && cp retargeted repo\n",
            fixture.path("answers").display()
        ),
    );

    let result = approved(&publisher, &preview).await;
    assert!(
        fixture
            .pushed()
            .contains(&format!("feat/x {}", preview.commit))
    );
    let calls = fixture.calls();
    assert!(!calls.contains("pr create"), "{calls}");
    let error = format!("{:#}", anyhow::Error::from(result.unwrap_err()));
    assert!(error.contains("was pushed to origin"), "{error}");
    let next = publisher.preview("feat/x").await.unwrap();
    assert_eq!(next.base, "release");
    assert_ne!(next.revision, preview.revision);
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
    let error = approved(&publisher, &preview).await.unwrap_err();
    assert!(
        format!("{:#}", anyhow::Error::from(error)).contains("tests failed"),
        "the hook's reason is passed on"
    );
    assert_eq!(fixture.pushed(), before);

    std::fs::remove_file(&hook).unwrap();
    fixture.answer("refuse", "no permission");
    let error = approved(&publisher, &preview).await.unwrap_err();
    let error = format!("{:#}", anyhow::Error::from(error));
    assert!(error.contains("was pushed to origin"), "{error}");
    assert!(error.contains("no permission"), "{error}");

    // The same yes still stands, so trying again finishes the job.
    std::fs::remove_file(fixture.path("answers/refuse")).unwrap();
    assert!(approved(&publisher, &preview).await.unwrap().created);
}

#[tokio::test]
async fn preview_checks_belong_to_the_local_branch_head() {
    use serde_json::json;
    let fixture = Fixture::new();
    let publisher = fixture.publisher();
    let mut list: serde_json::Value = serde_json::from_str(&open_on("main")).unwrap();
    let previous = fixture.git(&["rev-parse", "main"]);
    let local = fixture.git(&["rev-parse", "feat/x"]);
    list[0]["statusCheckRollup"] = json!([{"name":"Rust","conclusion":"FAILURE"}]);
    let mut revision = None;
    for head in [
        None,
        Some(previous.as_str()),
        Some(&local[..8]),
        Some(local.as_str()),
    ] {
        if let Some(head) = head {
            list[0]["headRefOid"] = json!(head);
        }
        fixture.answer("list", &list.to_string());
        let preview = publisher.preview("feat/x").await.unwrap();
        let pr = preview.pull_request.unwrap();
        assert_eq!(pr.number, 4);
        assert_eq!(preview.commit, local);
        if head == Some(local.as_str()) {
            assert_eq!(pr.checks.failures, ["Rust"]);
            assert_eq!(pr.checks.failed, 1);
        } else {
            assert_eq!(pr.checks, Checks::default(), "{head:?}");
        }
        // Check results changing cannot retarget or invalidate an approval.
        if let Some(previous) = revision.replace(preview.revision.clone()) {
            assert_eq!(preview.revision, previous);
        }
    }
    assert!(
        fixture
            .calls()
            .lines()
            .filter(|line| line.starts_with("pr list "))
            .all(|line| line.contains("headRefOid"))
    );
}

#[tokio::test]
async fn post_push_checks_wait_for_the_pushed_head() {
    use serde_json::json;
    let fixture = Fixture::new();
    fixture.git(&["push", "--quiet", "origin", "main:feat/x"]);
    let publisher = fixture.publisher();
    let mut list: serde_json::Value = serde_json::from_str(&open_on("main")).unwrap();
    list[0]["headRefOid"] = json!(fixture.git(&["rev-parse", "main"]));
    list[0]["statusCheckRollup"] = json!([{"name":"Rust","conclusion":"SUCCESS"}]);
    fixture.answer("list", &list.to_string());
    let preview = publisher.preview("feat/x").await.unwrap();
    let receipt = approved(&publisher, &preview).await.unwrap();
    assert!(!receipt.created);
    assert!(
        fixture
            .pushed()
            .contains(&format!("feat/x {}", receipt.commit))
    );

    // The branch has moved while GitHub still reports its previous green run.
    let mut view = list[0].take();
    let previous = view["headRefOid"].take();
    let green = view["statusCheckRollup"].take();
    for (head, checks, passed) in [
        (previous, green.clone(), 0),
        (json!(null), green.clone(), 0),
        (json!(receipt.commit), json!([]), 0),
        (json!(receipt.commit), green, 1),
    ] {
        view["headRefOid"] = head;
        view["statusCheckRollup"] = checks;
        fixture.answer("view", &view.to_string());
        let pr = publisher
            .status(&receipt.url, &receipt.commit)
            .await
            .unwrap();
        assert_eq!(pr.url, receipt.url);
        assert_eq!(
            pr.checks,
            Checks {
                passed,
                ..Checks::default()
            },
            "{view}"
        );
    }
    assert!(
        fixture
            .calls()
            .lines()
            .filter(|line| line.starts_with("pr view "))
            .all(|line| line.contains("headRefOid"))
    );
}

#[tokio::test]
async fn status_counts_check_runs_and_commit_statuses() {
    let fixture = Fixture::new();
    let commit = fixture.git(&["rev-parse", "feat/x"]);
    fixture.answer(
        "view",
        &serde_json::json!({"headRefOid":commit,"number":7,"url":"https://github.com/ada/project/pull/7","title":"feat: add x","state":"OPEN","isDraft":true,"headRepositoryOwner":{"login":"ada"},"statusCheckRollup":[
            {"name":"build","status":"COMPLETED","conclusion":"SUCCESS"},
            {"name":"docs","status":"COMPLETED","conclusion":"SKIPPED"},
            {"name":"lint","status":"COMPLETED","conclusion":"FAILURE"},
            {"name":"bench","status":"COMPLETED","conclusion":"CANCELLED"},
            {"name":"test","status":"IN_PROGRESS","conclusion":""},
            {"context":"deploy","state":"PENDING"},
            {"context":"coverage","state":"ERROR"}]}).to_string(),
    );
    let status = fixture
        .publisher()
        .status("https://github.com/ada/project/pull/7", &commit)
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

fn open_on(base: &str) -> String {
    serde_json::json!([{
        "number": 4,
        "url": "https://github.com/ada/project/pull/4",
        "title": "New feature",
        "state": "OPEN",
        "baseRefName": base,
        "headRefName": "feat/x",
        "headRepositoryOwner": {"login": "ada"},
        "headRepository": {"name": "project"}
    }])
    .to_string()
}

#[tokio::test]
async fn an_existing_pull_request_uses_its_own_base_and_needs_approval_after_retargeting() {
    let fixture = Fixture::new();
    fixture.git(&["branch", "release"]);
    fixture.commit("later.txt", "fix the release");
    fixture.answer("list", &open_on("release"));
    let publisher = fixture.publisher();
    let before = fixture.pushed();
    let update = publisher.preview("feat/x").await.unwrap();
    assert_eq!(update.base, "release");
    assert_eq!(update.commits, ["fix the release"]);
    assert!(
        fixture
            .calls()
            .lines()
            .any(|line| line.starts_with("pr list ") && line.contains("baseRefName"))
    );

    // The branch, PR number and repository default all stay the same.
    fixture.answer("list", &open_on("main"));
    assert!(matches!(
        approved(&publisher, &update).await,
        Err(FinishError::Changed)
    ));
    assert_eq!(fixture.pushed(), before);
    let next = publisher.preview("feat/x").await.unwrap();
    assert_eq!(next.base, "main");
    assert_eq!(next.commit_count, 2);
    let receipt = approved(&publisher, &next).await.unwrap();
    assert!(!receipt.created);
    assert_eq!(receipt.url, "https://github.com/ada/project/pull/4");
    assert!(!fixture.calls().contains("pr create"));
}

#[tokio::test]
async fn an_open_pull_request_without_a_base_cannot_be_approved() {
    let fixture = Fixture::new();
    let publisher = fixture.publisher();
    let before = fixture.pushed();
    let mut list: serde_json::Value = serde_json::from_str(&open_on("")).unwrap();
    fixture.answer("list", &list.to_string());
    assert!(publisher.preview("feat/x").await.is_err());
    list[0].as_object_mut().unwrap().remove("baseRefName");
    fixture.answer("list", &list.to_string());
    assert!(publisher.preview("feat/x").await.is_err());
    assert_eq!(fixture.pushed(), before);
}

#[tokio::test]
async fn retargeting_an_open_pull_request_during_push_cannot_report_a_confirmed_update() {
    let fixture = Fixture::new();
    fixture.answer("list", &open_on("main"));
    let publisher = fixture.publisher();
    let preview = publisher.preview("feat/x").await.unwrap();
    fixture.answer("retargeted", &open_on("release"));
    let hook = fixture.path("repo/.git/hooks/pre-push");
    std::fs::create_dir_all(hook.parent().unwrap()).unwrap();
    crate::util::git::write_test_script(
        &hook,
        &format!(
            "#!/bin/sh\ncd '{}' && cp retargeted list\n",
            fixture.path("answers").display()
        ),
    );

    let db = crate::storage::test_utils::TestStorage::new().await;
    let id = db.start_session().await;
    let error = publisher
        .publish(&request(&preview), &db.storage, id)
        .await
        .unwrap_err();
    let error = format!("{:#}", anyhow::Error::from(error));
    assert!(
        error.contains("was pushed to origin") && error.contains("/pr"),
        "{error}"
    );
    assert!(
        fixture
            .pushed()
            .contains(&format!("feat/x {}", preview.commit))
    );
    assert!(!fixture.calls().contains("pr create"));
    let approvals = db
        .storage
        .recent_authorization_decisions(id, 10)
        .await
        .unwrap();
    assert_eq!(approvals.len(), 1);
    assert!(approvals[0].subject.contains("ada/project:main"));
    assert!(approvals[0].subject.contains("Update PR #4"));
}

#[tokio::test]
async fn changing_the_fork_head_requires_new_approval_even_with_the_same_parent() {
    let fixture = Fixture::new();
    let fork = |name: &str| {
        serde_json::json!({
            "nameWithOwner": name,
            "url": format!("https://github.com/{name}"),
            "isFork": true,
            "parent": {"name":"project", "owner":{"login":"upstream"}},
            "defaultBranchRef": {"name":"main"}
        })
        .to_string()
    };
    fixture.answer("repo", &fork("ada/project"));
    fixture.answer(
        "parent",
        r#"{"nameWithOwner":"upstream/project","url":"https://github.com/upstream/project","isFork":false,"parent":null,"defaultBranchRef":{"name":"main"}}"#,
    );
    let publisher = fixture.publisher();
    let preview = publisher.preview("feat/x").await.unwrap();
    let before = fixture.pushed();
    for changed in ["bob/project", "ada/other"] {
        fixture.answer("repo", &fork(changed));
        assert!(matches!(
            approved(&publisher, &preview).await,
            Err(FinishError::Changed)
        ));
    }
    assert_eq!(fixture.pushed(), before);
    assert!(!fixture.calls().contains("pr create"));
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

#[tokio::test]
async fn a_child_directory_pass_cannot_replace_the_root_check_in_a_draft() {
    use crate::verification::test_utils::observed_check;

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let child = root.join("child");
    std::fs::create_dir(&child).unwrap();
    let command = "python3 -B -m unittest";
    let runs = [
        observed_check(root, root, "python3  -B -m unittest", "passed").await,
        observed_check(root, root, command, "failed").await,
        observed_check(root, &child, command, "passed").await,
    ];
    let text = checks_text(final_results(&runs));
    // The first spelling aliases the second. The other directory is independent.
    assert!(text.contains("`python3 -B -m unittest`: failed"), "{text}");
    assert_eq!(text.matches("unittest").count(), 2, "{text}");
    assert!(
        text.lines().any(|line| {
            line.contains(command) && line.contains("child") && line.contains("passed")
        }),
        "{text}"
    );
    assert!(!text.contains(root.to_str().unwrap()), "{text}");
}

#[test]
fn check_descriptions_preserve_shell_spacing_and_escape_line_breaks() {
    let commands = [
        ("test 'a b' = 'a b'", CheckOutcome::Passed),
        ("test 'a  b' = 'a b'", CheckOutcome::Failed),
        ("true\nfalse", CheckOutcome::Failed),
        ("true false", CheckOutcome::Passed),
        (
            "echo\nsk-ant-api03-abcdefghijklmnopqrstuvwxyz0123456789",
            CheckOutcome::Failed,
        ),
    ];
    let runs = commands.map(|(command, result)| run(command, result.label(), "final", "final"));
    let clean = Recheck {
        commit: "abc".into(),
        checks: commands
            .into_iter()
            .map(|(command, result)| RecheckedCommand {
                command: command.into(),
                result,
            })
            .collect(),
    };
    for text in [
        checks_text(final_results(&runs)),
        recheck_text(Some(clean), "abc"),
    ] {
        assert!(text.contains("`test 'a b' = 'a b'`: passed"), "{text}");
        assert!(text.contains("`test 'a  b' = 'a b'`: failed"), "{text}");
        assert!(text.contains(r"`true\nfalse`: failed"), "{text}");
        assert!(text.contains("`true false`: passed"), "{text}");
        assert!(!text.contains("sk-ant"), "{text}");
        assert_eq!(text.lines().count(), commands.len() + 2, "{text}");
    }
}

#[tokio::test]
async fn results_on_a_clean_copy_count_for_their_commit_only() {
    let fixture = Fixture::new();
    let sessions = crate::storage::test_utils::TestStorage::new().await;
    let id = sessions.start_session().await;
    let mut preview = fixture.publisher().preview("feat/x").await.unwrap();
    let check = |command: &str, result| RecheckedCommand {
        command: command.into(),
        result,
    };
    let mut recheck = Recheck {
        commit: preview.commit.clone(),
        checks: vec![
            check("make test", CheckOutcome::Passed),
            check("make lint", CheckOutcome::Failed),
            check("python3 -m unittest", CheckOutcome::Inconclusive),
        ],
    };
    for (commit, told) in [(preview.commit.clone(), true), ("c0".repeat(20), false)] {
        recheck.commit = commit;
        sessions
            .storage
            .record_session_recheck(id, &recheck)
            .await
            .unwrap();
        preview.body = "Adds x.".into();
        preview
            .describe_session(&sessions.storage, id)
            .await
            .unwrap();
        let expected = format!(
            "Adds x.\n\nChecks on a clean copy of {}:\n\n- `make test`: passed\n- `make lint`: failed\n- `python3 -m unittest`: inconclusive\n",
            short_commit(&preview.commit)
        );
        assert_eq!(preview.body, if told { &expected } else { "Adds x." });
    }
}
