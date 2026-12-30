//! Committing over HTTP: who may, what is refused, and safe retries.
use super::*;
use crate::workspace_trust::WorkspaceTrust;

fn git(root: &std::path::Path, args: &[&str]) -> String {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

fn init_git(root: &std::path::Path) {
    git(root, &["init", "--quiet", "--initial-branch=main"]);
    for (key, value) in [
        ("user.name", "Ada Example"),
        ("user.email", "ada@example.com"),
        ("commit.gpgsign", "false"),
    ] {
        git(root, &["config", key, value]);
    }
    // This fixture keeps its bonsai home inside the project.
    std::fs::write(root.join(".gitignore"), "*\n!*.md\n").unwrap();
    git(root, &["add", "--force", ".gitignore"]);
    git(root, &["commit", "--quiet", "-m", "initial"]);
}

async fn answer(request: reqwest::RequestBuilder) -> (StatusCode, Value) {
    let response = request.send().await.unwrap();
    (response.status(), response.json().await.unwrap())
}

#[tokio::test]
async fn finish_preview_revalidates_current_inputs_without_rewriting_history() {
    use crate::verification::test_utils::observed_check;

    let h = HttpFixture::new().await;
    h.f.factory
        .runtime
        .trust
        .set_state(WorkspaceTrust::Trusted)
        .await
        .unwrap();
    let path = format!("/sessions/{}/finish", h.f.id);
    let root = h.f.db.project_path();
    init_git(root);
    std::fs::write(root.join(".gitignore"), "*\n!*.md\n!cli.txt\n").unwrap();
    let input = root.join("cli.txt");
    std::fs::write(&input, "cli-ready\n").unwrap();
    let (status, before) = answer(h.get(&path)).await;
    assert_eq!(status, StatusCode::OK);
    assert!(before.get("check_summary").is_none());

    let command = "python3 -B -m unittest";
    let saved = vec![observed_check(root, root, command, "passed").await];
    let db = &h.f.db.storage;
    db.replace_verification_runs_snapshot(h.f.id, &saved)
        .await
        .unwrap();
    let (status, fresh) = answer(h.get(&path)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(fresh["check_summary"], "last check passed");
    assert_eq!(before["revision"], fresh["revision"]);
    std::fs::write(&input, "broken-cli\n").unwrap();
    let (status, stale) = answer(h.get(&path)).await;
    assert_eq!(status, StatusCode::OK);
    assert_ne!(fresh["revision"], stale["revision"]);
    assert_eq!(stale["check_summary"], "last check outdated");
    assert_eq!(db.load_verification_runs(h.f.id).await.unwrap(), saved);
    assert_eq!(std::fs::read_to_string(input).unwrap(), "broken-cli\n");

    let other = h.f.db.start_session().await;
    let (status, unrelated) = answer(h.get(&format!("/sessions/{other}/finish"))).await;
    assert_eq!(status, StatusCode::OK);
    assert!(unrelated.get("check_summary").is_none());
}

#[cfg(unix)]
#[tokio::test]
async fn finish_distinguishes_the_worktree_from_the_replayed_commit() {
    use crate::verification::test_utils::observed_check;

    let home = tempfile::TempDir::new().unwrap();
    let h = fork_tests::fork_fixture(home.path()).await;
    let id = h.f.id;
    let root = h.f.db.project_path();
    init_git(root);
    h.api.0.pool.release_idle(id).await.unwrap();
    h.post(
        &format!("/sessions/{id}/resume"),
        json!({"request_id":"isolated","isolation":"worktree"}),
    )
    .send()
    .await
    .unwrap()
    .error_for_status()
    .unwrap();
    let worktree = h.api.0.pool.worktree(id).unwrap().canonicalize().unwrap();
    std::fs::write(worktree.join("change.md"), "proposed").unwrap();
    let saved =
        vec![observed_check(&worktree, &worktree, "python3 -B -m unittest", "passed").await];
    let db = &h.f.db.storage;
    db.replace_verification_runs_snapshot(id, &saved)
        .await
        .unwrap();

    let path = format!("/sessions/{id}/finish");
    // A different HEAD with the same files, plus a local edit outside the
    // proposed commit, does not invalidate the worktree result.
    git(root, &["commit", "--allow-empty", "-qm", "move tip"]);
    std::fs::write(root.join("extra.md"), "other work").unwrap();
    let (status, same) = answer(h.get(&path)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(same["source"], "worktree");
    assert_eq!(same["check_summary"], "last check passed");

    git(root, &["add", "extra.md"]);
    git(root, &["commit", "-qm", "additional input"]);
    let (status, changed) = answer(h.get(&path)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        changed["check_summary"],
        "Commit unverified · Worktree only · last check passed"
    );
    assert_ne!(same["revision"], changed["revision"]);
    assert_eq!(db.load_verification_runs(id).await.unwrap(), saved);
    assert!(!worktree.join("extra.md").exists());

    // Combined results carry their own checks. Even when the parent has
    // none, the proposed commit can still differ from the tested tree.
    assert!(same.get("replay_differs").is_none());
    db.replace_verification_runs_snapshot(id, &[])
        .await
        .unwrap();
    let (status, combined) = answer(h.get(&path)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(combined["revision"], changed["revision"]);
    assert!(combined.get("check_summary").is_none());
    assert_eq!(combined["replay_differs"], true);
    assert_eq!(changed["replay_differs"], true);
}

#[tokio::test]
async fn finishing_needs_trust_and_workspace_grants_and_commits_once() {
    let h = HttpFixture::new().await;
    let path = format!("/sessions/{}/finish", h.f.id);
    let (status, body) = answer(h.get(&path)).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["error"]["code"], "workspace_untrusted");
    h.f.factory
        .runtime
        .trust
        .set_state(WorkspaceTrust::Trusted)
        .await
        .unwrap();

    // Outside Git there is a reason, not a list.
    let (status, body) = answer(h.get(&path)).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["error"]["code"], "finish_unavailable");

    let root = h.f.db.project_path();
    init_git(root);
    std::fs::write(root.join("notes.md"), "notes\n").unwrap();
    std::fs::write(root.join("mine.md"), "mine\n").unwrap();

    // One session's grant covers neither the other files nor a commit.
    let narrow = h
        .token(&["read", "control"], vec![h.f.id.as_i64()], 3600)
        .await;
    let url = format!("{}{path}", h.url);
    let (status, _) = answer(h.client.get(&url).bearer_auth(&narrow)).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let request = |shown: &Value, id: &str| {
        json!({"request_id":id,"revision":shown["revision"],"files":["notes.md"],
            "message":"docs: add notes","branch":"docs/notes"})
    };
    let (status, shown) = answer(h.get(&path)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(shown["files"].as_array().unwrap().len(), 2);
    assert!(shown.get("last_commit").is_none());
    let denied = h
        .client
        .post(&url)
        .bearer_auth(&narrow)
        .json(&request(&shown, "narrow"));
    assert_eq!(answer(denied).await.0, StatusCode::FORBIDDEN);

    // A checkout that moved, and a request that cannot work, commit nothing.
    std::fs::write(root.join("mine.md"), "changed\n").unwrap();
    let (status, body) = answer(h.post(&path, request(&shown, "stale"))).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["error"]["code"], "changes_moved");
    let (_, shown) = answer(h.get(&path)).await;
    let mut taken = request(&shown, "taken");
    taken["branch"] = json!("main");
    let (status, body) = answer(h.post(&path, taken)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"]["code"], "invalid_finish");
    assert!(
        body["error"]["message"]
            .as_str()
            .unwrap()
            .contains("already exists")
    );
    assert_eq!(git(root, &["rev-list", "--count", "--all"]).trim(), "1");

    // A lost response is retried without a second commit.
    let (status, receipt) = answer(h.post(&path, request(&shown, "commit"))).await;
    assert_eq!(status, StatusCode::OK, "{receipt}");
    assert_eq!(receipt["branch"], "docs/notes");
    // A fresh client sees the saved commit alongside the user's own edit.
    let (status, reopened) = answer(h.get(&path)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(reopened["files"][0]["path"], "mine.md");
    assert_eq!(
        reopened["last_commit"],
        json!({"branch":"docs/notes", "commit":receipt["commit"], "tip":receipt["commit"]})
    );
    let other = h.f.db.start_session().await;
    let (status, unrelated) = answer(h.get(&format!("/sessions/{other}/finish"))).await;
    assert_eq!(status, StatusCode::OK);
    assert!(unrelated.get("last_commit").is_none());

    let again = answer(h.post(&path, request(&shown, "commit"))).await;
    assert_eq!(again, (StatusCode::OK, receipt));
    assert_eq!(git(root, &["rev-list", "--count", "--all"]).trim(), "2");
    assert_eq!(git(root, &["status", "--porcelain"]), "?? mine.md\n");

    // The branch is known to the chat, and without a remote there is nowhere
    // to push it.
    let publish = format!("/sessions/{}/publish", h.f.id);
    let (status, body) = answer(h.get(&publish)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"]["code"], "invalid_finish");
    let yes = json!({"request_id":"push","revision":"unseen","branch":"docs/notes","title":"docs: add notes"});
    let narrow_push = h
        .client
        .post(format!("{}{publish}", h.url))
        .bearer_auth(&narrow)
        .json(&yes);
    assert_eq!(answer(narrow_push).await.0, StatusCode::FORBIDDEN);
    let mut other = yes.clone();
    other["branch"] = json!("main");
    let (status, body) = answer(h.post(&publish, other)).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["error"]["code"], "changes_moved");
    let (status, body) = answer(h.get(&format!("/sessions/{}/pull-request", h.f.id))).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["pull_request"], Value::Null);
    h.api.0.pool.shutdown(DRAIN_BUDGET).await.unwrap();
}

#[tokio::test]
async fn finish_tracks_the_saved_branch_and_refuses_to_publish_another_commit() {
    let h = HttpFixture::new().await;
    h.f.factory
        .runtime
        .trust
        .set_state(WorkspaceTrust::Trusted)
        .await
        .unwrap();
    let root = h.f.db.project_path();
    init_git(root);
    let id = h.f.id;
    let path = format!("/sessions/{id}/finish");
    let publish = format!("/sessions/{id}/publish");
    // A worktree or the terminal can finish a branch other than the one open here.
    git(root, &["switch", "--quiet", "-c", "docs/notes"]);
    git(
        root,
        &["commit", "--quiet", "--allow-empty", "-m", "the session"],
    );
    let saved = git(root, &["rev-parse", "HEAD"]);
    let saved = saved.trim();
    h.f.db
        .storage
        .record_session_commit(id, "docs/notes", saved)
        .await
        .unwrap();
    git(root, &["switch", "--quiet", "main"]);
    let (status, clean) = answer(h.get(&path)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(clean["branch"], "main");
    assert_eq!(clean["files"], json!([]));
    assert_eq!(
        clean["last_commit"],
        json!({"branch":"docs/notes", "commit":saved, "tip":saved})
    );

    // An external commit is not the session's, even on the same branch.
    git(root, &["switch", "--quiet", "docs/notes"]);
    git(
        root,
        &["commit", "--quiet", "--allow-empty", "-m", "someone else"],
    );
    let next = git(root, &["rev-parse", "HEAD"]);
    let (status, moved) = answer(h.get(&path)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        moved["last_commit"],
        json!({"branch":"docs/notes", "commit":saved, "tip":next.trim()})
    );
    let yes = json!({"request_id":"moved", "revision":"unseen", "branch":"docs/notes", "title":"docs: add notes"});
    for request in [h.get(&publish), h.post(&publish, yes)] {
        let (status, body) = answer(request).await;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        assert_eq!(body["error"]["code"], "changes_moved");
    }

    // A new reviewed commit by this session restores the normal preview path.
    std::fs::write(root.join("more.md"), "more\n").unwrap();
    let (_, shown) = answer(h.get(&path)).await;
    let request = json!({"request_id":"more", "revision":shown["revision"], "files":["more.md"], "message":"docs: more notes"});
    let (status, receipt) = answer(h.post(&path, request)).await;
    assert_eq!(status, StatusCode::OK, "{receipt}");
    let (_, updated) = answer(h.get(&path)).await;
    assert_eq!(
        updated["last_commit"],
        json!({"branch":"docs/notes", "commit":receipt["commit"], "tip":receipt["commit"]})
    );
    // This fixture has no remote, so a current commit gets as far as that refusal.
    let (_, body) = answer(h.get(&publish)).await;
    assert_eq!(body["error"]["code"], "invalid_finish");

    git(root, &["switch", "--quiet", "main"]);
    git(root, &["branch", "-D", "docs/notes"]);
    let (status, missing) = answer(h.get(&path)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        missing["last_commit"],
        json!({"branch":"docs/notes", "commit":receipt["commit"], "tip":null})
    );
    let (_, body) = answer(h.get(&publish)).await;
    assert_eq!(body["error"]["code"], "changes_moved");
    h.api.0.pool.shutdown(DRAIN_BUDGET).await.unwrap();
}

#[tokio::test]
async fn finish_draft_follows_the_edits_through_a_later_plan_and_a_rename() {
    use crate::protocol::{ExecutionGroup, ToolActivity, ToolStatus, TranscriptItem};

    let h = HttpFixture::new().await;
    h.f.factory
        .runtime
        .trust
        .set_state(WorkspaceTrust::Trusted)
        .await
        .unwrap();
    let root = h.f.db.project_path();
    init_git(root);
    let id = h.f.id;
    let path = format!("/sessions/{id}/finish");
    let storage = &h.f.db.storage;
    let user = |text: &str| TranscriptItem::UserMessage { text: text.into() };
    let tool = |id: &str, name: &str, args: Value| {
        let mut call = ToolActivity::new(id.into(), name.into(), args.to_string());
        call.status = ToolStatus::Succeeded;
        call
    };
    let edit = |id: &str, path: &str| {
        std::fs::write(root.join(path), "done\n").unwrap();
        let mut call = tool(id, "write", json!({"path": path}));
        call.diff = Some(Box::new(crate::diff::build_file_diff(
            path.into(),
            None,
            "done\n",
        )));
        call
    };
    let later = "Support parenthesized negative amounts in parse_amount";
    let mut items = vec![
        user("Please fix the comma handling in parse_amount for the imported records."),
        TranscriptItem::ExecutionGroup(ExecutionGroup {
            id: 1,
            finished: true,
            tools: vec![
                tool(
                    "name",
                    "set_session_title",
                    json!({"title":"Strip thousands separators"}),
                ),
                edit("parse", "parser.md"),
            ],
        }),
        user("Plan support for negative amounts."),
        TranscriptItem::ToolActivity(tool("plan", "plan_replace_draft", json!({"title":later}))),
    ];
    storage
        .replace_transcript_snapshot(id, &items)
        .await
        .unwrap();
    for title in [later, "My renamed chat"] {
        storage.set_session_summary(id, title).await.unwrap();
        let (status, shown) = answer(h.get(&path)).await;
        assert_eq!(status, StatusCode::OK, "{shown}");
        assert_eq!(shown["message"], "Strip thousands separators");
        assert_eq!(
            shown["suggested_branch"],
            "bonsai/strip-thousands-separators"
        );
    }

    git(root, &["branch", "bonsai/add-a-usage-guide"]);
    items.extend([
        user("Add a usage guide."),
        TranscriptItem::ToolActivity(edit("docs", "usage.md")),
    ]);
    storage
        .replace_transcript_snapshot(id, &items)
        .await
        .unwrap();
    let (_, shown) = answer(h.get(&path)).await;
    assert_eq!(shown["message"], "add 2 files");
    assert_eq!(shown["suggested_branch"], "bonsai/add-2-files");
    let choices = &shown["alternatives"]["files"];
    assert_eq!(choices[0]["message"], "Strip thousands separators");
    assert_eq!(choices[1]["message"], "Add a usage guide");
    assert_eq!(choices[1]["suggested_branch"], "bonsai/add-a-usage-guide-2");

    std::fs::remove_file(root.join("parser.md")).unwrap();
    let (_, shown) = answer(h.get(&path)).await;
    assert_eq!(shown["message"], "Add a usage guide");
    assert_eq!(shown["suggested_branch"], "bonsai/add-a-usage-guide-2");
    items.extend([
        user("Document dates."),
        TranscriptItem::ToolActivity(edit("more", "usage.md")),
    ]);
    storage
        .replace_transcript_snapshot(id, &items)
        .await
        .unwrap();
    let (_, shown) = answer(h.get(&path)).await;
    assert_eq!(
        shown["message"], "add usage.md",
        "conflicting subjects on one path"
    );
    h.api.0.pool.shutdown(DRAIN_BUDGET).await.unwrap();
}
