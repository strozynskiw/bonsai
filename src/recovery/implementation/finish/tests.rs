use super::super::tests::{isolated_run, recovery_fixture};
use super::*;

/// The recovery fixture with an identity of its own: `tracked.txt` is edited
/// and staged, `untracked.txt` is new, and only `tracked.txt` is committed.
async fn fixture() -> (tempfile::TempDir, Storage, PathBuf) {
    let (root, storage, repository) = recovery_fixture().await;
    let hooks = repository.join(".git/hooks");
    for (key, value) in [
        ("user.name", "Ada Example"),
        ("user.email", "ada@example.com"),
        ("commit.gpgsign", "false"),
        ("core.hooksPath", hooks.to_str().expect("UTF-8 path")),
    ] {
        git(&repository, &["config", key, value]).await;
    }
    git(&repository, &["branch", "-M", "main"]).await;
    (root, storage, repository)
}

async fn git(repository: &Path, args: &[&str]) -> String {
    run_git_stdout(repository, args)
        .await
        .expect("git should succeed")
}

fn read(repository: &Path, path: &str) -> String {
    std::fs::read_to_string(repository.join(path)).expect("file should be readable")
}

fn request(preview: &FinishPreview, destination: Destination) -> CommitRequest {
    CommitRequest {
        revision: preview.revision.clone(),
        files: preview.files.iter().map(|file| file.path.clone()).collect(),
        message: "Add the feature".into(),
        destination,
    }
}

fn new_branch(name: &str) -> Destination {
    Destination::New(name.into())
}

async fn commit_removing(
    storage: &Storage,
    id: &RecoveryId,
    request: &CommitRequest,
) -> std::result::Result<CommitReceipt, FinishError> {
    commit_worktree(storage, id, request, WorktreeAfter::Remove).await
}

async fn preview(storage: &Storage, id: &RecoveryId) -> FinishPreview {
    preview_worktree(storage, id, Default::default(), None)
        .await
        .expect("worktree should preview")
}

fn paths(preview: &FinishPreview) -> Vec<&str> {
    preview
        .files
        .iter()
        .map(|file| file.path.as_str())
        .collect()
}

/// Everything about the checkout a commit elsewhere must not touch.
async fn checkout_state(repository: &Path) -> [String; 4] {
    [
        git(repository, &["rev-parse", "HEAD"]).await,
        git(repository, &["symbolic-ref", "HEAD"]).await,
        git(repository, &["status", "--porcelain=v1", "-uall"]).await,
        git(repository, &["diff"]).await,
    ]
}

#[cfg(unix)]
fn hook(repository: &Path, name: &str, script: &str) {
    let path = repository.join(".git/hooks").join(name);
    std::fs::create_dir_all(path.parent().expect("hooks directory"))
        .expect("hooks directory should be created");
    crate::util::git::write_test_script(&path, &format!("#!/bin/sh\n{script}\n"));
}

#[tokio::test]
async fn a_worktree_becomes_one_commit_without_the_users_uncommitted_edits() {
    let (_root, storage, repository) = fixture().await;
    let id = isolated_run(&storage, &repository, &[("feature.txt", "feature\n")]).await;
    let before = checkout_state(&repository).await;
    let shown = preview(&storage, &id).await;
    assert_eq!(shown.source, FinishSource::Worktree);
    assert_eq!(paths(&shown), ["feature.txt"]);
    assert_eq!(shown.branch.as_deref(), Some("main"));
    assert_eq!(shown.blocked, None);
    assert!(shown.builds_on.is_empty());

    let receipt = commit_removing(&storage, &id, &request(&shown, new_branch("agent/feature")))
        .await
        .expect("worktree should commit");

    assert_eq!(receipt.branch, "agent/feature");
    assert_eq!(receipt.files, 1);
    assert_eq!(
        git(&repository, &["rev-parse", "agent/feature"]).await,
        receipt.commit
    );
    assert_eq!(
        git(
            &repository,
            &["log", "--format=%an <%ae>|%cn|%s", "main..agent/feature"]
        )
        .await,
        "Ada Example <ada@example.com>|Ada Example|Add the feature",
        "the branch holds exactly one commit, under the user's name"
    );
    assert_eq!(
        git(
            &repository,
            &["diff", "--name-only", "main", "agent/feature"]
        )
        .await,
        "feature.txt",
        "none of the user's uncommitted files are in it"
    );
    assert_eq!(checkout_state(&repository).await, before);
    let point = storage.recovery_point(&id).await.expect("record remains");
    assert_eq!(point.state, RecoveryState::Kept);
    assert!(point.worktree_path.is_none());
    assert_eq!(
        git(&repository, &["for-each-ref", "refs/bonsai"]).await,
        "",
        "no bonsai refs are left behind"
    );
}

#[tokio::test]
async fn the_current_branch_moves_forward_and_keeps_uncommitted_edits() {
    let (_root, storage, repository) = fixture().await;
    let id = isolated_run(&storage, &repository, &[("feature.txt", "feature\n")]).await;
    let staged = git(&repository, &["diff", "--cached"]).await;
    let shown = preview(&storage, &id).await;

    std::fs::write(repository.join(".gitignore"), "cache.txt\n").unwrap();
    std::fs::write(repository.join("cache.txt"), "cached\n").unwrap();
    let receipt = commit_removing(&storage, &id, &request(&shown, Destination::Current))
        .await
        .expect("worktree should commit");
    assert_eq!(read(&repository, "cache.txt"), "cached\n");

    assert_eq!(receipt.branch, "main");
    assert_eq!(
        git(&repository, &["rev-parse", "main"]).await,
        receipt.commit
    );
    assert_eq!(read(&repository, "feature.txt"), "feature\n");
    assert_eq!(read(&repository, "tracked.txt"), "working\n");
    assert_eq!(read(&repository, "untracked.txt"), "starting untracked\n");
    assert_eq!(git(&repository, &["diff", "--cached"]).await, staged);
    assert_eq!(
        storage.recovery_point(&id).await.expect("record").state,
        RecoveryState::Merged
    );
}

#[tokio::test]
async fn two_agents_land_as_two_commits() {
    let (_root, storage, repository) = fixture().await;
    let first = isolated_run(&storage, &repository, &[("a.txt", "a\n")]).await;
    let second = isolated_run(&storage, &repository, &[("b.txt", "b\n")]).await;
    let stale = preview(&storage, &second).await;

    for (id, message) in [(&first, "First agent"), (&second, "Second agent")] {
        let shown = preview(&storage, id).await;
        let mut request = request(&shown, Destination::Current);
        request.message = message.into();
        if id == &second {
            assert!(
                matches!(
                    commit_removing(
                        &storage,
                        id,
                        &CommitRequest {
                            revision: stale.revision.clone(),
                            ..request.clone()
                        }
                    )
                    .await,
                    Err(FinishError::Changed)
                ),
                "the branch moved since this preview"
            );
        }
        commit_removing(&storage, id, &request)
            .await
            .expect("each agent should land");
    }

    assert_eq!(
        git(&repository, &["log", "--format=%s", "--name-only", "-2"]).await,
        "Second agent\n\nb.txt\nFirst agent\n\na.txt"
    );
}

#[tokio::test]
async fn work_on_top_of_uncommitted_edits_waits_for_them() {
    let (_root, storage, repository) = fixture().await;
    let id = isolated_run(&storage, &repository, &[("tracked.txt", "agent\n")]).await;
    let before = checkout_state(&repository).await;
    let shown = preview(&storage, &id).await;
    assert_eq!(shown.builds_on, ["tracked.txt"]);
    let blocked = shown.blocked.clone().expect("the commit should be blocked");
    assert!(
        blocked.contains("your uncommitted edits to tracked.txt"),
        "{blocked}"
    );
    assert!(matches!(
        commit_removing(&storage, &id, &request(&shown, new_branch("agent/feature"))).await,
        Err(FinishError::Invalid(message)) if message == blocked
    ));
    assert_eq!(checkout_state(&repository).await, before);

    git(&repository, &["commit", "--quiet", "-am", "my edits"]).await;
    let shown = preview(&storage, &id).await;
    assert_eq!(shown.blocked, None, "committing them clears the way");
    commit_removing(&storage, &id, &request(&shown, new_branch("agent/feature")))
        .await
        .expect("worktree should commit");
    assert_eq!(
        git(&repository, &["show", "agent/feature:tracked.txt"]).await,
        "agent"
    );
}

#[tokio::test]
async fn edits_beside_the_users_own_are_separated() {
    let (_root, storage, repository) = fixture().await;
    let lines = |first: &str, last: &str| format!("{first}\n2\n3\n4\n5\n6\n7\n8\n{last}\n");
    std::fs::write(repository.join("tracked.txt"), lines("1", "9")).expect("write");
    git(&repository, &["commit", "--quiet", "-am", "longer file"]).await;
    std::fs::write(repository.join("tracked.txt"), lines("mine", "9")).expect("write");
    let result = lines("mine", "agent");
    let id = isolated_run(&storage, &repository, &[("tracked.txt", &result)]).await;

    let shown = preview(&storage, &id).await;
    assert_eq!(shown.blocked, None);
    assert_eq!(shown.builds_on, ["tracked.txt"], "the user is still told");
    commit_removing(&storage, &id, &request(&shown, new_branch("agent/feature")))
        .await
        .expect("worktree should commit");

    assert_eq!(
        git(&repository, &["show", "agent/feature:tracked.txt"]).await,
        lines("1", "agent").trim_end()
    );
    assert_eq!(read(&repository, "tracked.txt"), lines("mine", "9"));
}

#[tokio::test]
async fn a_checkout_that_cannot_take_the_commit_changes_nothing() {
    let (_root, storage, repository) = fixture().await;
    let id = isolated_run(&storage, &repository, &[("feature.txt", "feature\n")]).await;
    std::fs::write(repository.join("feature.txt"), "mine\n").expect("write");
    let before = checkout_state(&repository).await;
    let shown = preview(&storage, &id).await;

    let error = commit_removing(&storage, &id, &request(&shown, Destination::Current))
        .await
        .expect_err("an untracked file is in the way");
    let error = match error {
        FinishError::Git(error) => format!("{error:#}"),
        other => panic!("unexpected {other:?}"),
    };
    assert!(error.contains("Save to a new branch instead"), "{error}");
    assert_eq!(checkout_state(&repository).await, before);
    assert_eq!(read(&repository, "feature.txt"), "mine\n");

    let shown = preview(&storage, &id).await;
    assert_eq!(paths(&shown), ["feature.txt"], "the worktree is intact");
    commit_removing(&storage, &id, &request(&shown, new_branch("agent/feature")))
        .await
        .expect("a new branch should still work");
}

#[tokio::test]
async fn finishing_on_the_current_branch_preserves_ignored_local_files() {
    for (incoming, pattern, local) in [
        ("generated.txt", "generated.txt", "generated.txt"),
        ("build/output.txt", "build/", "build/output.txt"),
        ("output", "output/", "output/local.txt"),
        ("output/new.txt", "output", "output"),
    ] {
        let (_root, storage, repository) = fixture().await;
        let id = isolated_run(&storage, &repository, &[(incoming, "agent\n")]).await;
        let shown = preview(&storage, &id).await;
        // A build can create an ignored file even after the user previews.
        std::fs::write(repository.join(".gitignore"), format!("{pattern}\n")).unwrap();
        let file = repository.join(local);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, "local\n").unwrap();
        assert_eq!(git(&repository, &["check-ignore", local]).await, local);
        let before = checkout_state(&repository).await;
        let staged = git(&repository, &["diff", "--cached"]).await;

        let result = commit_removing(&storage, &id, &request(&shown, Destination::Current)).await;
        assert_eq!(
            read(&repository, local),
            "local\n",
            "{incoming} over {local}"
        );
        assert!(matches!(result, Err(FinishError::Git(_))), "{result:?}");
        assert_eq!(checkout_state(&repository).await, before);
        assert_eq!(git(&repository, &["diff", "--cached"]).await, staged);

        let shown = preview(&storage, &id).await;
        commit_removing(
            &storage,
            &id,
            &request(&shown, new_branch("agent/generated")),
        )
        .await
        .expect("the agent's result must still be recoverable");
        let saved = format!("agent/generated:{incoming}");
        assert_eq!(git(&repository, &["show", &saved]).await, "agent");
        assert_eq!(read(&repository, local), "local\n");
    }
}

#[cfg(unix)]
#[tokio::test]
async fn hooks_see_the_commit_and_a_refusal_restores_the_worktree() {
    let (_root, storage, repository) = fixture().await;
    let id = isolated_run(
        &storage,
        &repository,
        &[("feature.txt", "feature\n"), ("other.txt", "other\n")],
    )
    .await;
    let worktree = storage
        .recovery_point(&id)
        .await
        .expect("record")
        .worktree_path
        .expect("worktree");
    let status = git(&worktree, &["status", "--porcelain=v1", "-uall"]).await;
    let before = checkout_state(&repository).await;
    // Refuses, and names what it was asked to check.
    hook(
        &repository,
        "pre-commit",
        "git diff --cached --name-only >&2; cat tracked.txt >&2; exit 1",
    );
    let shown = preview(&storage, &id).await;

    let error = commit_removing(&storage, &id, &request(&shown, new_branch("agent/feature")))
        .await
        .expect_err("the hook refuses");
    let error = match error {
        FinishError::Git(error) => format!("{error:#}"),
        other => panic!("unexpected {other:?}"),
    };
    assert!(
        error.contains("feature.txt\nother.txt\ncommitted"),
        "the hook sees the change without the user's edits: {error}"
    );
    assert_eq!(checkout_state(&repository).await, before);
    assert_eq!(git(&repository, &["branch", "--list", "agent/*"]).await, "");
    assert_eq!(read(&worktree, "tracked.txt"), "working\n");
    assert_eq!(read(&worktree, "feature.txt"), "feature\n");
    assert_eq!(
        git(&worktree, &["status", "--porcelain=v1", "-uall"]).await,
        status,
        "the worktree is as the agent left it"
    );

    hook(&repository, "pre-commit", "exit 0");
    let shown = preview(&storage, &id).await;
    commit_removing(&storage, &id, &request(&shown, new_branch("agent/feature")))
        .await
        .expect("the same work commits once the hook allows it");
}

#[tokio::test]
async fn a_worktree_is_committed_whole_or_not_at_all() {
    let (_root, storage, repository) = fixture().await;
    let id = isolated_run(&storage, &repository, &[("a.txt", "a\n"), ("b.txt", "b\n")]).await;
    let shown = preview(&storage, &id).await;
    let mut partial = request(&shown, new_branch("agent/feature"));
    partial.files.truncate(1);
    assert!(matches!(
        commit_removing(&storage, &id, &partial).await,
        Err(FinishError::Invalid(_))
    ));
    let taken = request(&shown, new_branch("main"));
    assert!(matches!(
        commit_removing(&storage, &id, &taken).await,
        Err(FinishError::Invalid(_))
    ));

    let empty = isolated_run(&storage, &repository, &[]).await;
    let shown = preview(&storage, &empty).await;
    assert!(shown.files.is_empty());
    assert!(matches!(
        commit_removing(&storage, &empty, &request(&shown, new_branch("agent/x"))).await,
        Err(FinishError::Invalid(_))
    ));
}

#[tokio::test]
async fn a_live_session_keeps_working_and_commits_again() {
    let (_root, storage, repository) = fixture().await;
    let mut workspace = RecoveryWorkspace::prepare(
        storage.clone(),
        &repository,
        RecoveryMode::Worktree,
        ApprovalLevel::Ask,
    )
    .await
    .expect("recovery should prepare")
    .expect("worktree should be enabled");
    let id = workspace.id().clone();
    let copy = workspace.execution_path().to_path_buf();
    let write = |path: &str, text: &str| {
        std::fs::write(copy.join(path), text).expect("worktree file should be written");
    };

    write("a.txt", "a\n");
    let shown = preview(&storage, &id).await;
    let first = commit_worktree(
        &storage,
        &id,
        &request(&shown, new_branch("agent/first")),
        WorktreeAfter::KeepWorking,
    )
    .await
    .expect("a live worktree should commit");
    assert_eq!(
        git(&repository, &["diff", "--name-only", "main", &first.commit]).await,
        "a.txt"
    );
    assert_eq!(read(&copy, "tracked.txt"), "working\n");
    assert_eq!(read(&copy, "untracked.txt"), "starting untracked\n");
    assert_eq!(read(&copy, "a.txt"), "a\n");
    let settled = preview(&storage, &id).await;
    assert!(settled.files.is_empty(), "{:?}", settled.files);

    write("b.txt", "b\n");
    write("tracked.txt", "agent\n");
    let shown = preview(&storage, &id).await;
    assert_eq!(paths(&shown), ["b.txt", "tracked.txt"]);
    assert_eq!(
        shown.builds_on,
        ["tracked.txt"],
        "still known as the user's edit"
    );
    assert!(shown.blocked.is_some());
    write("tracked.txt", "working\n");
    let shown = preview(&storage, &id).await;
    let second = commit_worktree(
        &storage,
        &id,
        &request(&shown, Destination::Current),
        WorktreeAfter::KeepWorking,
    )
    .await
    .expect("later work should commit on its own");
    assert_eq!(
        git(
            &repository,
            &["show", "--format=", "--name-only", &second.commit]
        )
        .await,
        "b.txt"
    );
    workspace
        .finalize()
        .await
        .expect("the session should end as usual");
    assert_eq!(
        storage.recovery_point(&id).await.expect("record").state,
        RecoveryState::Ready
    );
}

#[tokio::test]
async fn later_work_goes_on_the_sessions_own_branch() {
    let (root, storage, repository) = fixture().await;
    let workspace = RecoveryWorkspace::prepare(
        storage.clone(),
        &repository,
        RecoveryMode::Worktree,
        ApprovalLevel::Ask,
    )
    .await
    .expect("recovery should prepare")
    .expect("worktree should be enabled");
    let id = workspace.id().clone();
    let copy = workspace.execution_path().to_path_buf();
    let write = |text: &str| {
        std::fs::write(copy.join("a.txt"), text).expect("worktree file should be written");
    };
    let onto = async |branch: &str| {
        let shown = preview_worktree(&storage, &id, Default::default(), Some(branch))
            .await
            .expect("worktree should preview");
        shown.continues.map(|session| {
            if session.blocked.is_none() {
                let elsewhere = shown.blocked.as_deref();
                assert!(elsewhere.is_some_and(|why| why.contains("builds on agent/first")));
            }
            let files = shown.files.iter().map(|file| file.path.clone()).collect();
            let request = CommitRequest {
                revision: session.revision,
                files,
                message: "Repair it".into(),
                destination: Destination::Existing(session.branch),
            };
            (request, session.blocked)
        })
    };
    let commit = async |request: &CommitRequest| {
        commit_worktree(&storage, &id, request, WorktreeAfter::KeepWorking).await
    };

    write("one\n");
    let shown = preview(&storage, &id).await;
    let first = commit(&request(&shown, new_branch("agent/first")))
        .await
        .expect("a live worktree should commit");
    assert!(onto("agent/gone").await.is_none());
    assert!(onto("main").await.is_none(), "that is the current branch");

    // The line exists only on the session's branch, so `main` cannot take it.
    write("two\n");
    let shown = preview(&storage, &id).await;
    assert!(shown.blocked.is_some());
    let before = checkout_state(&repository).await;
    let (repair, blocked) = onto("agent/first").await.expect("the branch exists");
    assert_eq!(blocked, None);
    let second = commit(&repair).await.expect("its branch takes more work");
    assert_eq!(second.branch, "agent/first");
    assert_eq!(
        git(&repository, &["rev-parse", "agent/first", "agent/first^"]).await,
        format!("{}\n{}", second.commit, first.commit)
    );
    assert_eq!(
        git(&repository, &["show", "agent/first:a.txt"]).await,
        "two"
    );
    assert_eq!(checkout_state(&repository).await, before);
    assert_eq!(read(&copy, "a.txt"), "two\n");
    assert!(preview(&storage, &id).await.files.is_empty());

    // A branch that moved, or that someone has open, is left alone.
    write("three\n");
    let (stale, _) = onto("agent/first").await.expect("the branch exists");
    git(&repository, &["branch", "-f", "agent/first", &first.commit]).await;
    assert!(matches!(commit(&stale).await, Err(FinishError::Changed)));
    let elsewhere = root.path().join("elsewhere");
    let folder = elsewhere.to_str().expect("UTF-8 path");
    git(&repository, &["worktree", "add", folder, "agent/first"]).await;
    let (request, blocked) = onto("agent/first").await.expect("the branch exists");
    assert!(blocked.is_some_and(|reason| reason.contains("is checked out in")));
    assert!(matches!(
        commit(&request).await,
        Err(FinishError::Invalid(_))
    ));
    assert_eq!(
        git(&repository, &["rev-parse", "agent/first"]).await,
        first.commit
    );
    assert_eq!(read(&copy, "a.txt"), "three\n");
}
