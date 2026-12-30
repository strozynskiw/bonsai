use super::super::tests::{isolated_run, recovery_fixture};
use super::*;

type Files = &'static [(&'static str, &'static str)];

/// A clean project holding `files`, committed.
async fn project(files: Files) -> (tempfile::TempDir, Storage, PathBuf) {
    let (root, storage, repository) = recovery_fixture().await;
    write(&repository, files);
    commit(&repository, "start").await;
    (root, storage, repository)
}

fn write(folder: &Path, files: Files) {
    for (path, text) in files {
        std::fs::write(folder.join(path), text).expect("file should be written");
    }
}

fn read(folder: &Path, path: &str) -> String {
    std::fs::read_to_string(folder.join(path)).expect("file should be readable")
}

async fn git(repository: &Path, args: &[&str]) -> String {
    run_git_stdout_os(
        repository,
        args.iter().map(OsString::from),
        &recovery_identity(),
    )
    .await
    .expect("git should succeed")
}

async fn commit(repository: &Path, message: &str) {
    git(repository, &["add", "-A"]).await;
    git(repository, &["commit", "-q", "-m", message]).await;
}

/// A finished run that did `work` in its worktree.
async fn run(
    storage: &Storage,
    repository: &Path,
    work: impl AsyncFnOnce(&Path),
) -> (RecoveryId, PathBuf) {
    let mut workspace = RecoveryWorkspace::prepare(
        storage.clone(),
        repository,
        RecoveryMode::Worktree,
        ApprovalLevel::Ask,
    )
    .await
    .expect("recovery should prepare")
    .expect("worktree should be enabled");
    let folder = workspace.execution_path().to_path_buf();
    work(&folder).await;
    workspace.finalize().await.expect("result should capture");
    (workspace.id().clone(), folder)
}

async fn settle(
    storage: &Storage,
    id: &RecoveryId,
    choices: &[(&str, &[Choice])],
) -> std::result::Result<Settled, FinishError> {
    let revision = conflicts(storage, id)
        .await
        .expect("conflicts should read")
        .revision;
    let choices = choices
        .iter()
        .map(|(path, picked)| (path.to_string(), picked.to_vec()))
        .collect();
    settle_conflicts(storage, id, &revision, &choices).await
}

async fn outlook(storage: &Storage, id: &RecoveryId) -> MergeOutlook {
    preview(storage, id)
        .await
        .expect("preview should read")
        .merge
}

fn both(project: &str, base: &str, agent: &str) -> Part {
    Part::Both {
        project: project.into(),
        base: base.into(),
        agent: agent.into(),
    }
}

fn same(text: &str) -> Part {
    Part::Same(text.into())
}

/// `a.txt` conflicts twice around lines only one side changed, and `b.txt`
/// is the agent's alone.
async fn two_conflicts() -> (tempfile::TempDir, Storage, PathBuf, RecoveryId, PathBuf) {
    let (root, storage, repository) =
        project(&[("a.txt", "one\n1\n2\n3\ntwo\n4\n5\n6\nseven\n")]).await;
    let (id, worktree) = run(&storage, &repository, async |folder| {
        write(
            folder,
            &[
                ("a.txt", "ONE agent\n1\n2\n3\nTWO agent\n4\n5\n6\nseven\n"),
                ("b.txt", "agent\n"),
            ],
        );
    })
    .await;
    write(
        &repository,
        &[(
            "a.txt",
            "ONE project\n1\n2\n3\nTWO project\n4\n5\n6\nSEVEN\n",
        )],
    );
    (root, storage, repository, id, worktree)
}

#[tokio::test]
async fn each_conflict_is_decided_on_its_own_and_only_the_worktree_changes() {
    let (_root, storage, repository, id, worktree) = two_conflicts().await;
    let set = conflicts(&storage, &id).await.expect("conflicts read");
    assert_eq!(
        set.conflicts,
        [Conflict {
            path: "a.txt".into(),
            body: ConflictBody::Lines(vec![
                both("ONE project\n", "one\n", "ONE agent\n"),
                same("1\n2\n3\n"),
                both("TWO project\n", "two\n", "TWO agent\n"),
                same("4\n5\n6\nSEVEN\n"),
            ]),
        }]
    );
    let before = git(&repository, &["status", "--porcelain=v1", "-uall"]).await;

    let settled = settle(&storage, &id, &[("a.txt", &[Choice::Agent, Choice::Both])])
        .await
        .expect("choices should settle");

    assert_eq!(settled.open, Vec::<String>::new());
    assert_eq!(settled.request, None);
    let merged = "ONE agent\n1\n2\n3\nTWO project\nTWO agent\n4\n5\n6\nSEVEN\n";
    assert_eq!(read(&worktree, "a.txt"), merged);
    assert_eq!(
        read(&repository, "a.txt"),
        "ONE project\n1\n2\n3\nTWO project\n4\n5\n6\nSEVEN\n",
        "the project waits for the merge"
    );
    assert_eq!(
        git(&repository, &["status", "--porcelain=v1", "-uall"]).await,
        before
    );
    assert_eq!(outlook(&storage, &id).await, MergeOutlook::Clean);

    merge(&storage, &id).await.expect("the merge is clean now");
    assert_eq!(read(&repository, "a.txt"), merged);
    assert_eq!(read(&repository, "b.txt"), "agent\n");
}

#[tokio::test]
async fn an_edit_made_meanwhile_is_shown_before_anything_is_settled() {
    let (_root, storage, repository, id, worktree) = two_conflicts().await;
    let shown = conflicts(&storage, &id).await.expect("conflicts read");
    write(&repository, &[("a.txt", "rewritten\n")]);
    let agents = read(&worktree, "a.txt");

    let refused = settle_conflicts(&storage, &id, &shown.revision, &Choices::new()).await;

    assert!(matches!(refused, Err(FinishError::Changed)), "{refused:?}");
    assert_eq!(read(&worktree, "a.txt"), agents);
    assert_eq!(read(&repository, "a.txt"), "rewritten\n");
}

#[tokio::test]
async fn open_conflicts_go_to_the_agent_and_do_not_land() {
    let (_root, storage, repository, id, worktree) = two_conflicts().await;
    let settled = settle(
        &storage,
        &id,
        &[("a.txt", &[Choice::Project, Choice::Open])],
    )
    .await
    .expect("open conflicts are allowed");

    assert_eq!(settled.open, ["a.txt"]);
    let request = settled.request.expect("the agent is asked");
    assert!(
        request.contains("- `a.txt`: both versions are in the file"),
        "{request}"
    );
    assert_eq!(
        read(&worktree, "a.txt"),
        "ONE project\n1\n2\n3\n<<<<<<< project\nTWO project\n||||||| before\ntwo\n=======\nTWO agent\n>>>>>>> agent\n4\n5\n6\nSEVEN\n"
    );
    assert_eq!(
        outlook(&storage, &id).await,
        MergeOutlook::Open(vec!["a.txt".into()])
    );
    let refused = merge(&storage, &id).await.expect_err("markers never land");
    assert!(
        refused
            .to_string()
            .contains("a.txt still has conflict markers"),
        "{refused:#}"
    );
    let finish = preview_worktree(&storage, &id, Default::default(), None)
        .await
        .expect("finish should preview");
    assert!(
        finish
            .blocked
            .is_some_and(|reason| reason.contains("conflict markers")),
        "a commit is refused too"
    );
    assert!(
        finish.conflicts.is_empty(),
        "there is nothing left to choose"
    );

    // The agent finishes the edit.
    write(
        &worktree,
        &[("a.txt", "ONE project\n1\n2\n3\nTWO\n4\n5\n6\nSEVEN\n")],
    );
    let point = storage.recovery_point(&id).await.expect("point loads");
    capture_result(&storage, &point)
        .await
        .expect("work is captured");
    merge(&storage, &id).await.expect("the result lands");
    assert_eq!(
        read(&repository, "a.txt"),
        "ONE project\n1\n2\n3\nTWO\n4\n5\n6\nSEVEN\n"
    );
}

#[tokio::test]
async fn deleted_binary_and_renamed_files_are_taken_from_one_side() {
    let (_root, storage, repository) = project(&[
        ("gone.txt", "keep\n"),
        ("kept.txt", "keep\n"),
        ("image.bin", "a\0b"),
        ("old.txt", "one\ntwo\nthree\nfour\n"),
    ])
    .await;
    let (id, worktree) = run(&storage, &repository, async |folder| {
        for path in ["gone.txt", "kept.txt"] {
            std::fs::remove_file(folder.join(path)).expect("file should go");
        }
        write(folder, &[("image.bin", "a\0agent")]);
        std::fs::rename(folder.join("old.txt"), folder.join("agent.txt")).expect("rename");
    })
    .await;
    write(
        &repository,
        &[
            ("gone.txt", "changed\n"),
            ("kept.txt", "changed\n"),
            ("image.bin", "a\0project"),
        ],
    );
    std::fs::rename(repository.join("old.txt"), repository.join("mine.txt")).expect("rename");

    let set = conflicts(&storage, &id).await.expect("conflicts read");
    let version = |path: &str, text: Option<&str>, bytes: usize| Version {
        path: path.into(),
        bytes,
        text: text.map(str::to_string),
    };
    let shown: Vec<_> = set
        .conflicts
        .iter()
        .map(|conflict| (conflict.path.as_str(), conflict.body.clone()))
        .collect();
    let versions =
        |project: Vec<Version>, agent: Vec<Version>| ConflictBody::Versions { project, agent };
    let lines = "one\ntwo\nthree\nfour\n";
    assert_eq!(
        shown,
        [
            (
                "mine.txt",
                versions(
                    vec![version("mine.txt", Some(lines), lines.len())],
                    vec![version("agent.txt", Some(lines), lines.len())],
                )
            ),
            (
                "gone.txt",
                versions(vec![version("gone.txt", Some("changed\n"), 8)], vec![])
            ),
            (
                "image.bin",
                versions(
                    vec![version("image.bin", None, 9)],
                    vec![version("image.bin", None, 7)],
                )
            ),
            (
                "kept.txt",
                versions(vec![version("kept.txt", Some("changed\n"), 8)], vec![])
            ),
        ]
    );

    let invalid = settle(&storage, &id, &[("image.bin", &[Choice::Both])]).await;
    assert!(
        matches!(invalid, Err(FinishError::Invalid(_))),
        "{invalid:?}"
    );
    let settled = settle(
        &storage,
        &id,
        &[
            ("gone.txt", &[Choice::Agent]),
            ("kept.txt", &[Choice::Project]),
            ("image.bin", &[Choice::Agent]),
            ("mine.txt", &[Choice::Agent]),
        ],
    )
    .await
    .expect("choices should settle");
    assert!(settled.open.is_empty());
    assert!(!worktree.join("gone.txt").exists());

    merge(&storage, &id).await.expect("the merge is clean now");
    assert!(!repository.join("gone.txt").exists());
    assert_eq!(read(&repository, "kept.txt"), "changed\n");
    assert_eq!(read(&repository, "image.bin"), "a\0agent");
    assert!(!repository.join("mine.txt").exists());
    assert_eq!(read(&repository, "agent.txt"), lines);
}

#[tokio::test]
async fn a_live_run_keeps_working_on_top_of_the_project() {
    let (_root, storage, repository) =
        project(&[("a.txt", "one\n"), (".gitignore", "deps\n")]).await;
    let workspace = RecoveryWorkspace::prepare(
        storage.clone(),
        &repository,
        RecoveryMode::Worktree,
        ApprovalLevel::Ask,
    )
    .await
    .expect("recovery should prepare")
    .expect("worktree should be enabled");
    let worktree = workspace.execution_path();
    write(worktree, &[("a.txt", "agent\n"), ("deps", "installed\n")]);
    write(&repository, &[("a.txt", "project\n"), ("new.txt", "new\n")]);
    commit(&repository, "move on").await;

    let blocked = preview_worktree(&storage, workspace.id(), Default::default(), None)
        .await
        .expect("finish should preview");
    assert_eq!(blocked.conflicts, ["a.txt"]);
    assert!(blocked.blocked.is_some());

    settle(
        &storage,
        workspace.id(),
        &[("a.txt", &[Choice::Text("merged\n".into())])],
    )
    .await
    .expect("a live worktree settles");

    assert_eq!(read(worktree, "a.txt"), "merged\n");
    assert_eq!(
        read(worktree, "new.txt"),
        "new\n",
        "the project's work is here"
    );
    assert_eq!(read(worktree, "deps"), "installed\n", "ignored files stay");
    let ready = preview_worktree(&storage, workspace.id(), Default::default(), None)
        .await
        .expect("finish should preview");
    assert_eq!(ready.blocked, None);
    let files: Vec<_> = ready.files.iter().map(|file| file.path.as_str()).collect();
    assert_eq!(files, ["a.txt"], "only the agent's own change is committed");
}

#[tokio::test]
async fn files_without_a_last_newline_keep_it_that_way() {
    let (_root, storage, repository) = project(&[("a.txt", "one\ntwo")]).await;
    let id = isolated_run(&storage, &repository, &[("a.txt", "one\nagent")]).await;
    write(&repository, &[("a.txt", "one\nproject")]);
    settle(&storage, &id, &[("a.txt", &[Choice::Agent])])
        .await
        .expect("choice should settle");
    merge(&storage, &id).await.expect("merge");
    assert_eq!(read(&repository, "a.txt"), "one\nagent");
}

#[tokio::test]
async fn a_choice_for_something_else_is_refused() {
    let (_root, storage, _repository, id, _worktree) = two_conflicts().await;
    for choices in [
        [("other.txt", &[Choice::Agent][..])],
        [("a.txt", &[Choice::Agent][..])],
    ] {
        let refused = settle(&storage, &id, &choices).await;
        assert!(
            matches!(refused, Err(FinishError::Invalid(_))),
            "{refused:?}"
        );
    }
}

#[test]
fn a_line_that_looks_like_a_marker_stays_text() {
    let sign = |sign: &str| sign.repeat(MARKER_SIZE);
    let merged = format!(
        "Title\n=======\n{} project\nmine\n=======\n{} before\nold\n{}\nyours\n{} agent\n",
        sign("<"),
        sign("|"),
        sign("="),
        sign(">"),
    );
    assert_eq!(
        parts_of(&merged),
        [
            same("Title\n=======\n"),
            both("mine\n=======\n", "old\n", "yours\n"),
        ]
    );
}
