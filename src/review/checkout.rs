//! The files and changes of a pull request, away from the user's checkout.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::Context;

use super::diff_files;
use super::pull_request::PullRequestDiff;
use super::reach::{self, Place};
use crate::forge::pull_request::PullRequest;
use crate::util::git::{
    ensure_git_success, git_output_within, optional_git_stdout, run_git, run_git_bytes,
    run_git_stdout,
};

const FETCH_TIMEOUT: Duration = Duration::from_secs(300);

/// A plain copy of the pull request's files, removed when dropped. It is no
/// Git worktree, so no hook of the repository runs for it.
#[derive(Debug)]
pub(crate) struct PullRequestCheckout {
    _folder: tempfile::TempDir,
    files: PathBuf,
    /// The reviewed commit.
    pub commit: String,
    pub diff: PullRequestDiff,
    /// Hints on what else the pull request may affect.
    pub reach: Vec<String>,
}

impl PullRequestCheckout {
    pub(crate) fn files(&self) -> &Path {
        &self.files
    }

    /// Fetches the pull request into the repository at `repository`, which
    /// keeps its branches, index and files.
    ///
    /// # Errors
    ///
    /// Fails when Git cannot fetch it, and when there is nothing to review.
    pub(crate) async fn fetch(
        repository: &Path,
        pull_request: &PullRequest,
    ) -> anyhow::Result<Self> {
        let refs = format!("refs/bonsai/review/{}", std::process::id());
        let (base, head) = (format!("{refs}/base"), format!("{refs}/head"));
        let fetched = Self::fetch_refs(repository, pull_request, &base, &head).await;
        let checkout = match fetched {
            Ok(()) => Self::from_refs(repository, pull_request, &base, &head).await,
            Err(error) => Err(error),
        };
        for name in [base, head] {
            if let Err(error) = run_git_stdout(repository, &["update-ref", "-d", &name]).await {
                tracing::debug!(%error, "could not remove the review ref");
            }
        }
        checkout
    }

    async fn fetch_refs(
        repository: &Path,
        pull_request: &PullRequest,
        base: &str,
        head: &str,
    ) -> anyhow::Result<()> {
        let address = &pull_request.address;
        let args = [
            "fetch".to_string(),
            "--quiet".to_string(),
            "--no-tags".to_string(),
            "--no-write-fetch-head".to_string(),
            "--no-recurse-submodules".to_string(),
            "--".to_string(),
            remote(repository, pull_request).await?,
            format!("+refs/pull/{}/head:{head}", address.number),
            format!("+refs/heads/{}:{base}", pull_request.base_branch),
        ];
        let output = git_output_within(
            FETCH_TIMEOUT,
            repository,
            args.map(OsString::from),
            &[("GIT_TERMINAL_PROMPT", OsString::from("0"))],
            None,
        )
        .await?;
        ensure_git_success(&output).with_context(|| format!("Could not fetch {address}"))
    }

    async fn from_refs(
        repository: &Path,
        pull_request: &PullRequest,
        base: &str,
        head: &str,
    ) -> anyhow::Result<Self> {
        let commit = run_git_stdout(repository, &["rev-parse", head]).await?;
        let diff = run_git_bytes(
            repository,
            [
                "-c",
                "core.quotePath=false",
                "diff",
                "--no-color",
                "--no-ext-diff",
                "--no-textconv",
                "--src-prefix=a/",
                "--dst-prefix=b/",
                &format!("{base}...{head}"),
            ]
            .map(OsString::from),
            &[],
        )
        .await?;
        let text = String::from_utf8_lossy(&diff);
        let diff = PullRequestDiff::parse(&text);
        anyhow::ensure!(
            !diff.is_empty(),
            "{} changes nothing that is not in {} already.",
            pull_request.address,
            pull_request.base_branch
        );

        let folder = tempfile::Builder::new()
            .prefix("bonsai-review-")
            .tempdir()
            .context("Could not create a temporary folder")?;
        let files = folder.path().canonicalize()?.join("files");
        std::fs::create_dir(&files)?;
        let env = [
            (
                "GIT_INDEX_FILE",
                folder.path().join("index").into_os_string(),
            ),
            // Large files stay pointers instead of being downloaded.
            ("GIT_LFS_SKIP_SMUDGE", OsString::from("1")),
        ];
        run_git(repository, ["read-tree", head].map(OsString::from), &env).await?;
        let mut prefix = OsString::from("--prefix=");
        prefix.push(&files);
        prefix.push("/");
        let copy = [
            OsString::from("checkout-index"),
            OsString::from("--all"),
            prefix,
        ];
        run_git(repository, copy, &env).await?;
        let place = Place {
            repository,
            history: base,
            files: &files,
        };
        let reach = reach::hints(place, &diff_files(&text)).await;
        Ok(Self {
            _folder: folder,
            files,
            commit,
            diff,
            reach,
        })
    }
}

/// The name of the remote that leads to the pull request's repository, which
/// has the user's way to sign in, or else its address.
async fn remote(repository: &Path, pull_request: &PullRequest) -> anyhow::Result<String> {
    let address = &pull_request.address;
    let remotes = optional_git_stdout(
        repository,
        &["config", "--get-regexp", r"^remote\..*\.url$"],
    )
    .await?
    .unwrap_or_default();
    let known = remotes.lines().find_map(|line| {
        let (key, url) = line.split_once(' ')?;
        let name = key.strip_prefix("remote.")?.strip_suffix(".url")?;
        (address.is_at(url) && !name.starts_with('-')).then(|| name.to_string())
    });
    Ok(known.unwrap_or_else(|| format!("https://{}/{}.git", address.host, address.repository)))
}

#[cfg(all(test, unix))]
pub(crate) mod test_utils {
    use std::path::{Path, PathBuf};
    use std::process::Command;

    pub(crate) fn git(directory: &Path, args: &[&str]) -> String {
        let output = Command::new("git")
            .current_dir(directory)
            .args(["-c", "user.name=T", "-c", "user.email=t@example.com"])
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "git {args:?}: {output:?}");
        String::from_utf8(output.stdout).unwrap().trim().to_string()
    }

    /// A clone whose remote `ada/engine` holds pull request 12: `run.py` on
    /// `main`, changed by the pull request.
    pub(crate) fn clone_with_pull_request(root: &Path, before: &str, after: &str) -> PathBuf {
        let remote = root.join("ada/engine.git");
        std::fs::create_dir_all(&remote).unwrap();
        git(&remote, &["init", "--quiet", "--bare", "-b", "main"]);
        let clone = root.join("clone");
        std::fs::create_dir(&clone).unwrap();
        git(&clone, &["init", "--quiet", "-b", "main"]);
        let url = remote.display().to_string();
        git(&clone, &["remote", "add", "upstream", &url]);
        std::fs::write(clone.join("run.py"), before).unwrap();
        git(&clone, &["add", "."]);
        git(&clone, &["commit", "--quiet", "-m", "base"]);
        git(&clone, &["push", "--quiet", "upstream", "main"]);
        std::fs::write(clone.join("run.py"), after).unwrap();
        git(&clone, &["commit", "--quiet", "-am", "change"]);
        git(
            &clone,
            &["push", "--quiet", "upstream", "HEAD:refs/pull/12/head"],
        );
        git(&clone, &["reset", "--quiet", "--hard", "HEAD~1"]);
        // The base moves on after the pull request was opened.
        std::fs::write(clone.join("later.py"), "later\n").unwrap();
        git(&clone, &["add", "."]);
        git(&clone, &["commit", "--quiet", "-m", "later"]);
        git(&clone, &["push", "--quiet", "upstream", "main"]);
        clone
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::test_utils::{clone_with_pull_request, git};
    use super::*;
    use crate::forge::pull_request::test_pull_request;

    #[tokio::test]
    async fn the_pull_request_is_copied_without_touching_the_checkout() {
        let root = tempfile::tempdir().unwrap();
        let clone = clone_with_pull_request(root.path(), "save()\n", "save()\nif dry: stop()\n");
        std::fs::write(clone.join("run.py"), "my own edit\n").unwrap();
        let hook = clone.join(".git/hooks/post-checkout");
        crate::util::git::write_test_script(&hook, "#!/bin/sh\ntouch ran\n");
        let before = git(&clone, &["status", "--porcelain=v2", "--branch"]);

        let checkout = PullRequestCheckout::fetch(&clone, &test_pull_request())
            .await
            .unwrap();

        let files = checkout.files().to_path_buf();
        let read = |name: &str| std::fs::read_to_string(files.join(name));
        assert_eq!(read("run.py").unwrap(), "save()\nif dry: stop()\n");
        assert!(read("later.py").is_err() && !files.join(".git").exists());
        assert_eq!(checkout.diff.summary(), "1 file +1 −0");
        assert_eq!(
            git(&clone, &["status", "--porcelain=v2", "--branch"]),
            before
        );
        assert!(!clone.join("ran").exists());
        assert_eq!(git(&clone, &["for-each-ref", "refs/bonsai"]), "");
        drop(checkout);
        assert!(!files.exists());
    }

    #[tokio::test]
    async fn what_a_pull_request_reaches_is_found_in_its_own_version() {
        let root = tempfile::tempdir().unwrap();
        let before = "def save():\n    pass\n";
        let clone = clone_with_pull_request(root.path(), before, "def save(dry):\n    pass\n");
        std::fs::write(clone.join("use.py"), "save()\n").unwrap();
        git(&clone, &["add", "."]);
        git(&clone, &["commit", "--quiet", "-m", "use it"]);
        git(&clone, &["push", "--quiet", "upstream", "main"]);
        std::fs::write(clone.join("run.py"), "def save(dry):\n    pass\n").unwrap();
        git(&clone, &["commit", "--quiet", "-am", "change"]);
        let head = ["push", "-qf", "upstream", "HEAD:refs/pull/12/head"];
        git(&clone, &head);
        // The user's own files may be of another version.
        git(&clone, &["reset", "--quiet", "--hard", "HEAD~2"]);

        let checkout = PullRequestCheckout::fetch(&clone, &test_pull_request())
            .await
            .unwrap();
        assert_eq!(
            checkout.reach,
            ["`save` changed for its users. Mentioned in use.py."]
        );
    }

    #[tokio::test]
    async fn a_pull_request_without_changes_is_not_reviewed() {
        let root = tempfile::tempdir().unwrap();
        let clone = clone_with_pull_request(root.path(), "save()\n", "stop()\n");
        git(
            &clone,
            &[
                "push",
                "--quiet",
                "--force",
                "upstream",
                "HEAD:refs/pull/12/head",
            ],
        );
        let error = PullRequestCheckout::fetch(&clone, &test_pull_request()).await;
        assert!(error.unwrap_err().to_string().contains("changes nothing"));
    }
}
