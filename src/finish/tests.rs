use super::*;

struct Repo {
    dir: tempfile::TempDir,
}

impl Repo {
    /// One commit holding `mine.txt` and `shared.txt`, on `main`.
    fn new() -> Self {
        let repo = Self::unborn();
        repo.write("mine.txt", "mine\n");
        repo.write("shared.txt", "shared\n");
        repo.git(&["add", "."]);
        repo.git(&["commit", "--quiet", "-m", "initial"]);
        repo
    }

    fn unborn() -> Self {
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::create_dir_all(dir.path().join("repo")).unwrap();
        let repo = Self { dir };
        repo.git(&["init", "--quiet", "--initial-branch=main"]);
        for (key, value) in [
            ("user.name", "Ada Example"),
            ("user.email", "ada@example.com"),
            ("commit.gpgsign", "false"),
            ("core.hooksPath", ".git/hooks"),
        ] {
            repo.git(&["config", key, value]);
        }
        repo
    }

    fn root(&self) -> PathBuf {
        self.dir.path().join("repo")
    }

    fn home(&self) -> PathBuf {
        self.dir.path().join("home")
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

    #[cfg(unix)]
    fn hook(&self, name: &str, script: &str) {
        let path = self.root().join(".git/hooks").join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        crate::util::git::write_test_script(&path, &format!("#!/bin/sh\n{script}\n"));
    }

    async fn preview(&self, owned: &[&str]) -> FinishPreview {
        let owned = owned.iter().map(|path| path.to_string()).collect();
        preview(&self.home(), &self.root(), &owned, "Add review example")
            .await
            .unwrap()
    }

    async fn commit(
        &self,
        files: &[&str],
        destination: Destination,
    ) -> Result<CommitReceipt, FinishError> {
        let request = CommitRequest {
            revision: self.preview(&[]).await.revision,
            files: files.iter().map(|path| path.to_string()).collect(),
            message: "feat: add review example\n\n#1 stays in the body".into(),
            destination,
        };
        commit(&self.home(), &self.root(), &request).await
    }

    fn state(&self) -> (String, String, String) {
        (
            self.git(&["status", "--porcelain=v1", "--branch"]),
            self.git(&["for-each-ref"]),
            self.git(&["diff", "--cached"]),
        )
    }
}

fn new_branch(name: &str) -> Destination {
    Destination::NewBranch(name.into())
}

#[tokio::test]
async fn preview_tells_the_sessions_files_from_the_users_and_changes_nothing() {
    let repo = Repo::new();
    repo.write("mine.txt", "my own edit\n");
    repo.write("src/new file.rs", "one\ntwo\n");
    std::fs::remove_file(repo.root().join("shared.txt")).unwrap();
    let before = repo.state();
    let absolute = repo.root().canonicalize().unwrap().join("shared.txt");
    let shown = repo
        .preview(&["src/new file.rs", absolute.to_str().unwrap()])
        .await;
    let files: Vec<_> = shown
        .files
        .iter()
        .map(|f| (f.path.as_str(), f.added, f.removed, f.kind, f.owned))
        .collect();
    assert_eq!(
        files,
        [
            ("mine.txt", 1, 1, ChangeKind::Modified, false),
            ("shared.txt", 0, 1, ChangeKind::Deleted, true),
            ("src/new file.rs", 2, 0, ChangeKind::Added, true),
        ]
    );
    assert_eq!(shown.branch.as_deref(), Some("main"));
    assert_eq!(shown.blocked, None);
    assert_eq!(repo.state(), before);
}

#[tokio::test]
async fn commit_takes_only_the_chosen_files_under_the_users_name() {
    let repo = Repo::new();
    repo.write("mine.txt", "staged by me\n");
    repo.git(&["add", "mine.txt"]);
    repo.write("mine.txt", "and edited again\n");
    repo.write("new[1].txt", "new\n");
    repo.write("new1.txt", "not this one\n");
    std::fs::remove_file(repo.root().join("shared.txt")).unwrap();
    let staged = repo.git(&["diff", "--cached", "--", "mine.txt"]);

    let receipt = repo
        .commit(
            &["new[1].txt", "shared.txt"],
            new_branch("feat/review-example"),
        )
        .await
        .unwrap();
    assert_eq!(receipt.branch, "feat/review-example");
    assert_eq!(receipt.files, 2);
    assert_eq!(receipt.commit, repo.git(&["rev-parse", "HEAD"]).trim());
    assert_eq!(
        repo.git(&["show", "--format=%an <%ae>|%B", "--name-status", "HEAD"]),
        "Ada Example <ada@example.com>|feat: add review example\n\n\
         #1 stays in the body\n\n\nA\tnew[1].txt\nD\tshared.txt\n"
    );
    // One commit on top of an untouched main, and my own work as I left it.
    assert_eq!(repo.git(&["rev-list", "--count", "main..HEAD"]).trim(), "1");
    assert_eq!(
        repo.git(&["diff", "--cached", "--", "mine.txt"]),
        staged,
        "the partly staged file keeps its staged half"
    );
    assert_eq!(
        repo.git(&["status", "--porcelain=v1"]),
        "MM mine.txt\n?? new1.txt\n"
    );
}

#[tokio::test]
async fn commit_can_go_to_the_current_branch_and_start_a_repository() {
    let repo = Repo::unborn();
    repo.write("first.txt", "first\n");
    let receipt = repo
        .commit(&["first.txt"], Destination::CurrentBranch)
        .await
        .unwrap();
    assert_eq!(receipt.branch, "main");
    assert_eq!(repo.git(&["rev-list", "--count", "main"]).trim(), "1");
}

#[cfg(unix)]
#[tokio::test]
async fn a_refusing_hook_leaves_the_branch_index_and_files_alone() {
    for unborn in [false, true] {
        let repo = if unborn { Repo::unborn() } else { Repo::new() };
        repo.write("staged.txt", "staged\n");
        repo.git(&["add", "staged.txt"]);
        repo.write("new.txt", "new\n");
        repo.hook("pre-commit", "echo 'lint: no tabs' >&2; exit 1");
        let before = repo.state();
        for destination in [new_branch("feat/x"), Destination::CurrentBranch] {
            let error = repo.commit(&["new.txt"], destination).await.unwrap_err();
            assert!(matches!(error, FinishError::Git(_)));
            assert!(error.to_string().contains("lint: no tabs"), "{error}");
            assert_eq!(repo.state(), before, "unborn: {unborn}");
        }
    }
}

#[tokio::test]
async fn a_missing_git_identity_says_what_to_set() {
    let repo = Repo::new();
    repo.write("new.txt", "new\n");
    repo.git(&["config", "user.name", ""]);
    let before = repo.state();
    let error = repo
        .commit(&["new.txt"], new_branch("feat/x"))
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("git config --global user.name"), "{error}");
    assert!(!error.contains("fatal"), "{error}");
    assert_eq!(repo.state(), before);

    repo.git(&["config", "user.name", "Ada Example"]);
    repo.commit(&["new.txt"], new_branch("feat/x"))
        .await
        .unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn a_refusing_hook_returns_to_a_detached_head() {
    let repo = Repo::new();
    repo.git(&["checkout", "--quiet", "--detach"]);
    repo.write("new.txt", "new\n");
    let error = repo
        .commit(&["new.txt"], Destination::CurrentBranch)
        .await
        .unwrap_err();
    assert!(matches!(error, FinishError::Invalid(_)));
    repo.hook("pre-commit", "exit 1");
    let before = repo.state();
    repo.commit(&["new.txt"], new_branch("feat/x"))
        .await
        .unwrap_err();
    assert_eq!(repo.state(), before);
}

#[tokio::test]
async fn commit_refuses_what_the_user_did_not_see_or_cannot_have() {
    let repo = Repo::new();
    repo.write("new.txt", "new\n");
    let stale = repo.preview(&[]).await.revision;
    repo.write("new.txt", "changed after the preview\n");
    let before = repo.state();
    let request = |revision: &str, files: &[&str], message: &str, destination| CommitRequest {
        revision: revision.into(),
        files: files.iter().map(|path| path.to_string()).collect(),
        message: message.into(),
        destination,
    };
    let current = repo.preview(&[]).await.revision;
    let error = commit(
        &repo.home(),
        &repo.root(),
        &request(&stale, &["new.txt"], "x", Destination::CurrentBranch),
    )
    .await
    .unwrap_err();
    assert!(matches!(error, FinishError::Changed));
    for (files, message, destination) in [
        (vec!["new.txt"], "  \n", Destination::CurrentBranch),
        (vec![], "x", Destination::CurrentBranch),
        (vec!["mine.txt"], "x", Destination::CurrentBranch),
        (vec!["../outside"], "x", Destination::CurrentBranch),
        (vec!["new.txt"], "x", new_branch("main")),
        (vec!["new.txt"], "x", new_branch("bad..name")),
        (vec!["new.txt"], "x", new_branch("--force")),
        (vec!["new.txt"], "x", new_branch("@{-1}")),
        (vec!["new.txt"], "x", new_branch("")),
    ] {
        let error = commit(
            &repo.home(),
            &repo.root(),
            &request(&current, &files, message, destination),
        )
        .await
        .unwrap_err();
        assert!(matches!(error, FinishError::Invalid(_)), "{error}");
    }
    assert_eq!(repo.state(), before);
}

#[tokio::test]
async fn an_unfinished_merge_blocks_committing() {
    let repo = Repo::new();
    repo.git(&["checkout", "--quiet", "-b", "other"]);
    repo.write("other.txt", "other\n");
    repo.git(&["add", "."]);
    repo.git(&["commit", "--quiet", "-m", "other"]);
    repo.git(&["checkout", "--quiet", "main"]);
    repo.git(&["merge", "--quiet", "--no-ff", "--no-commit", "other"]);
    let shown = repo.preview(&[]).await;
    assert!(shown.blocked.unwrap().contains("merge"));
    let error = repo
        .commit(&["other.txt"], Destination::CurrentBranch)
        .await
        .unwrap_err();
    assert!(matches!(error, FinishError::Invalid(_)));
}

#[tokio::test]
async fn a_project_inside_a_repository_sees_only_its_own_files() {
    let repo = Repo::new();
    repo.write("app/main.rs", "fn main() {}\n");
    repo.write("elsewhere.txt", "not this project\n");
    let owned = BTreeSet::from(["main.rs".to_string()]);
    let shown = preview(&repo.home(), &repo.root().join("app"), &owned, "")
        .await
        .unwrap();
    assert_eq!(shown.files.len(), 1);
    assert_eq!(shown.files[0].path, "app/main.rs");
    assert!(shown.files[0].owned);
}

#[test]
fn drafts_follow_the_repositorys_style() {
    let file = |path: &str, kind| FinishFile {
        path: path.into(),
        added: 1,
        removed: 0,
        kind,
        owned: true,
    };
    let added = [file("src/a.rs", ChangeKind::Added)];
    let edited = [file("src/a.rs", ChangeKind::Modified)];
    let docs = [file("docs/a.md", ChangeKind::Modified)];
    for (title, files, typed, expected) in [
        (
            "Add review example.",
            &added,
            true,
            "feat: add review example",
        ),
        ("Add review example.", &added, false, "Add review example"),
        ("Fix the parser", &edited, true, "fix: fix the parser"),
        ("README tidy-up", &docs, true, "docs: README tidy-up"),
        ("fix(ui): keep focus", &edited, true, "fix(ui): keep focus"),
        ("", &edited, true, "chore: update a.rs"),
    ] {
        assert_eq!(draft_message(title, files, typed), expected);
    }
    let long = draft_message(&"word ".repeat(40), &added, true);
    assert!(long.chars().count() <= MAX_SUBJECT_CHARS && long.ends_with("word"));
}

#[tokio::test]
async fn suggested_branches_are_valid_and_unused() {
    assert_eq!(
        branch_for("feat(ui)!: Add Review/example, v2"),
        "feat/add-review-example-v2"
    );
    assert_eq!(branch_for("Zażółć"), "bonsai/za");
    assert_eq!(branch_for(""), "bonsai/work");
    let repo = Repo::new();
    repo.git(&["branch", "bonsai/add-review-example"]);
    repo.write("new.txt", "new\n");
    assert_eq!(
        repo.preview(&["new.txt"]).await.suggested_branch,
        "bonsai/add-review-example-2"
    );
}
